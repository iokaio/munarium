// SPDX-License-Identifier: Apache-2.0
//! REST routes for the sealed evidence plane.
//!
//! Thin by design: every handler resolves the principal, then calls one
//! `evidence_api::op_*`. The semantics live in `evidence_api`, so a gRPC twin
//! would be a translation rather than a rewrite — the same service/DTO split
//! the rest of this tree keeps.
//!
//! The plane is **REST-only in v1**; the plan says so explicitly, and nothing
//! about sealing wants a streaming RPC.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;

use crate::evidence_api;
use crate::evidence_api::ApiResult;
use crate::middleware::uid_or_anonymous;
use crate::state::AppState;
use munarium_api_types as dto;

/// `POST /v1/evidence` — seal an artifact inline, or take an upload grant.
///
/// Inline accepts up to 8 MiB after base64 decoding in a JSON envelope of
/// at most 13,281,964 bytes. Omit the bytes to request an upload grant.
///
/// Idempotent by the domain tuple `(tenant, logical_result_hash,
/// policy_version, authorization_class)` — a retrying Matrix replica re-seals
/// nothing, and needs no `Idempotency-Key` header for that: this route does
/// not consult the header-keyed idempotency store the other commands use,
/// because the domain key is the stronger guarantee (it holds across
/// replicas and across headers).
///
/// Auth: static **rw**, or a capability token carrying the `evidence` scope,
/// which must additionally **dominate the class the manifest declares**. A
/// principal cannot seal evidence it could not itself read.
#[utoipa::path(post, path = "/v1/evidence",
    request_body = dto::SealEvidenceRequest,
    responses((status = 200, body = dto::SealEvidenceResponse),
              (status = 403, body = dto::Problem, description = "no evidence scope, or sealing above the caller's class"),
              (status = 409, body = dto::Problem, description = "the bytes do not match the declared hash or length"),
              (status = 413, body = dto::Problem, description = "over the inline cap; use the grant flow")),
    tag = "evidence")]
pub async fn seal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::SealEvidenceRequest>,
) -> ApiResult<Json<dto::SealEvidenceResponse>> {
    let uid = uid_or_anonymous(uid.as_ref());
    let access = evidence_api::evidence_access(&state, &headers, &uid).await?;
    Ok(Json(
        evidence_api::op_seal(&state, &access, &req.manifest, req.bytes_base64.as_deref()).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct GrantParams {
    /// The grant id handed back by the sealing call.
    pub grant: String,
}

/// `PUT /v1/evidence/{id}/bytes?grant=<id>` — the grant flow's upload step.
///
/// The bytes are verified against the manifest BEFORE the grant is spent, so a
/// corrupt upload can be retried; burning a single-use grant on a client-side
/// error would turn a recoverable mistake into an unrecoverable one.
#[utoipa::path(put, path = "/v1/evidence/{evidence_id}/bytes",
    params(("grant" = String, Query, description = "the single-use grant id from the seal response")),
    request_body(content = Vec<u8>, content_type = "application/octet-stream",
        description = "the artifact bytes"),
    responses((status = 204, description = "stored"),
              (status = 403, body = dto::Problem, description = "grant unknown, expired, already used, or for another artifact"),
              (status = 409, body = dto::Problem, description = "the bytes do not match the declared hash or length")),
    tag = "evidence")]
pub async fn put_bytes(
    State(state): State<Arc<AppState>>,
    Path(evidence_id): Path<String>,
    Query(q): Query<GrantParams>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    staged: Option<axum::Extension<evidence_api::upload::FromFile>>,
    body: axum::body::Bytes,
) -> ApiResult<axum::http::StatusCode> {
    let uid = uid_or_anonymous(uid.as_ref());
    let access = evidence_api::evidence_access(&state, &headers, &uid).await?;
    let file = staged.as_ref().and_then(|staged| staged.take());
    if let (Some(_), Some(pool)) = (&staged, state.pg_pool()) {
        let len = file.as_ref().map_or(body.len(), |file| file.len());
        munarium_store_pg::quota::renew(pool, &access.tenant_id, len).await?;
    }
    let upload = match file {
        Some(file) => evidence_api::upload::Upload::File(file),
        None => body.into(),
    };
    evidence_api::op_put_bytes(&state, &access, &evidence_id, &q.grant, upload).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// `POST /v1/evidence/{id}/commit` — make a granted artifact citable.
///
/// Re-reads the stored bytes and verifies both declared facts again. Commit is
/// the moment an artifact becomes citable, so it is the moment "these bytes
/// are that hash" has to be true — not merely the moment an upload happened to
/// return 204.
#[utoipa::path(post, path = "/v1/evidence/{evidence_id}/commit",
    responses((status = 200, body = dto::CommitEvidenceResponse),
              (status = 409, body = dto::Problem, description = "bytes missing or hash mismatch")),
    tag = "evidence")]
pub async fn commit(
    State(state): State<Arc<AppState>>,
    Path(evidence_id): Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
) -> ApiResult<Json<dto::CommitEvidenceResponse>> {
    let uid = uid_or_anonymous(uid.as_ref());
    let access = evidence_api::evidence_access(&state, &headers, &uid).await?;
    Ok(Json(
        evidence_api::op_commit(&state, &access, &evidence_id).await?,
    ))
}

/// `GET /v1/evidence/{id}` — the manifest, access-checked and audited.
///
/// A session that does not dominate the artifact's authorization class is
/// refused with `evidence-forbidden`, whose detail says nothing about the
/// artifact — learning "this exists and is above you" is itself a disclosure.
/// A purged artifact answers `evidence-expired` rather than 404, because the
/// citation was real and the retention policy is the honest reason it no
/// longer resolves.
#[utoipa::path(get, path = "/v1/evidence/{evidence_id}",
    responses((status = 200, body = dto::EvidenceManifestResponse),
              (status = 403, body = dto::Problem, description = "the session does not dominate the artifact's class"),
              (status = 409, body = dto::Problem, description = "manifest registered but bytes never committed"),
              (status = 410, body = dto::Problem, description = "purged under its retention policy")),
    tag = "evidence")]
pub async fn get_manifest(
    State(state): State<Arc<AppState>>,
    Path(evidence_id): Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    mcp: Option<axum::Extension<crate::mcp::McpInner>>,
) -> ApiResult<Json<dto::EvidenceManifestResponse>> {
    let uid = uid_or_anonymous(uid.as_ref());
    let access = evidence_api::evidence_read_access(&state, &headers, &uid).await?;
    let invocation_id = mcp
        .as_ref()
        .map(|axum::Extension(m)| m.invocation_id.as_str());
    Ok(Json(
        evidence_api::op_get_manifest(&state, &access, &evidence_id, invocation_id).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct RowParams {
    #[serde(default)]
    pub from: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /v1/evidence/{id}/rows?from=&limit=` — a bounded, audited window.
///
/// Range-capped at 10,000 rows and audited per call. Served for the canonical
/// CSV form only: Parquet artifacts are sealed and replayed byte-for-byte but
/// not decoded here, because pulling a Parquet reader into the image to
/// paginate rows is a large dependency for a convenience, and G1 — replay — is
/// about the bytes, which are intact either way.
#[utoipa::path(get, path = "/v1/evidence/{evidence_id}/rows",
    params(("from" = Option<usize>, Query, description = "zero-based first row, default 0"),
           ("limit" = Option<usize>, Query, description = "default 100, capped at 10000")),
    responses((status = 200, body = dto::EvidenceRowsResponse, description = "CSV records keyed by manifest column name. From Server 1.7.0, a sealed NULL is JSON null and every other cell is a string, including the empty string."),
              (status = 403, body = dto::Problem, description = "the session does not dominate the artifact's class"),
              (status = 409, body = dto::Problem, description = "manifest registered without committed bytes, or stored bytes fail hash or length verification"),
              (status = 410, body = dto::Problem, description = "purged under its retention policy"),
              (status = 422, body = dto::Problem, description = "evidence-malformed: sealed CSV is malformed or manifest has duplicate column names")),
    tag = "evidence")]
pub async fn get_rows(
    State(state): State<Arc<AppState>>,
    Path(evidence_id): Path<String>,
    Query(q): Query<RowParams>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    mcp: Option<axum::Extension<crate::mcp::McpInner>>,
) -> ApiResult<axum::response::Response> {
    let uid = uid_or_anonymous(uid.as_ref());
    let access = evidence_api::evidence_read_access(&state, &headers, &uid).await?;
    let invocation_id = mcp
        .as_ref()
        .map(|axum::Extension(m)| m.invocation_id.as_str());
    let (rows, room) = evidence_api::op_get_rows(
        &state,
        &access,
        &evidence_id,
        q.from.unwrap_or(0),
        q.limit.unwrap_or_else(evidence_api::default_row_limit),
        invocation_id,
    )
    .await?;
    Ok(axum::response::IntoResponse::into_response((
        axum::Extension(room),
        Json(rows),
    )))
}

#[derive(Debug, Deserialize)]
pub struct AccessesParams {
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /v1/evidence/{id}/accesses` — the resolution audit for one artifact.
///
/// **Mgmt-gated**, not evidence-scoped: this answers "who has been reading
/// this?", which is an operator's question about the deployment rather than a
/// participant's question about the data. A service that can seal evidence has
/// no business enumerating who read it.
///
/// Returns *that* reads happened — uid, kind, outcome, time — and never the
/// rows themselves.
#[utoipa::path(get, path = "/v1/evidence/{evidence_id}/accesses",
    params(("limit" = Option<usize>, Query, description = "default 100, capped at 1000")),
    responses((status = 200, body = dto::EvidenceAccessesResponse),
              (status = 403, body = dto::Problem, description = "mgmt role required")),
    tag = "evidence")]
pub async fn get_accesses(
    State(state): State<Arc<AppState>>,
    Path(evidence_id): Path<String>,
    Query(q): Query<AccessesParams>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::EvidenceAccessesResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let limit = q
        .limit
        .unwrap_or(munarium_core::evidence::DEFAULT_ACCESSES_LIMIT);
    let limit =
        crate::limit_notice::adjust(munarium_limits::Limit::EvidenceAccess, limit as i128) as usize;
    let mut rows =
        evidence_api::op_accesses(&state, &ctx.tenant_id, &evidence_id, limit + 1).await?;
    let truncated = crate::report_page::cut(&mut rows, limit);
    Ok(Json(dto::EvidenceAccessesResponse {
        evidence_id,
        truncated,
        accesses: rows
            .into_iter()
            .map(|a| dto::EvidenceAccessDto {
                uid: a.uid,
                kind: a.kind,
                row_from: a.row_from,
                row_limit: a.row_limit,
                outcome: a.outcome,
                at: a.at,
            })
            .collect(),
    }))
}

/// `DELETE /v1/evidence/{evidence_id}` — purge one artifact's bytes now.
///
/// **Mgmt-gated.** Retention is an operator's decision, not a participant's: a
/// service that can seal evidence must not be able to destroy it.
///
/// Refuses `evidence-on-hold` (409) when a legal hold is in force — which is
/// what makes a hold mean anything, and what keeps that slug a reachable
/// refusal rather than dead vocabulary. The metadata row survives with
/// `purged_at`, so every citation keeps resolving as `evidence-expired`.
#[utoipa::path(delete, path = "/v1/evidence/{evidence_id}",
    responses((status = 200, body = dto::PurgeEvidenceResponse),
              (status = 403, body = dto::Problem, description = "mgmt role required"),
              (status = 409, body = dto::Problem, description = "under legal hold or evidence-delete-retry during a store move")),
    tag = "evidence")]
pub async fn purge(
    State(state): State<Arc<AppState>>,
    Path(evidence_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::PurgeEvidenceResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let purged = evidence_api::op_purge(&state, &ctx.tenant_id, &evidence_id).await?;
    Ok(Json(dto::PurgeEvidenceResponse {
        evidence_id,
        purged,
        state: "purged".into(),
    }))
}

/// `POST /v1/evidence/{evidence_id}/legal-hold` — place or lift a hold.
///
/// **Mgmt-gated**, for the same reason as purge. A hold survives an expiry: an
/// artifact past its retention date but under hold is skipped by the janitor
/// indefinitely, which is exactly what a hold is for.
#[utoipa::path(post, path = "/v1/evidence/{evidence_id}/legal-hold",
    request_body = dto::LegalHoldRequest,
    responses((status = 204, description = "hold placed or lifted"),
              (status = 403, body = dto::Problem, description = "mgmt role required"),
              (status = 404, body = dto::Problem, description = "no such artifact")),
    tag = "evidence")]
pub async fn legal_hold(
    State(state): State<Arc<AppState>>,
    Path(evidence_id): Path<String>,
    headers: HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::LegalHoldRequest>,
) -> ApiResult<axum::http::StatusCode> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    evidence_api::op_set_legal_hold(&state, &ctx.tenant_id, &evidence_id, req.hold).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[cfg(test)]
pub(crate) mod tests {
    //! The sealed evidence plane, end to end over the router.
    //!
    //! These are the required tests for the evidence plane,
    //! written against the router rather than the service functions, because
    //! every one is really a question about the *API's* behavior: what a
    //! caller may seal, what a caller may read, and what a caller learns when
    //! refused.
    //!
    //! The memory store backs them, so they run in every contributor's `cargo
    //! test` with no database.
    //!
    //! Package 1 left one deliberate omission here: nothing asserted that a
    //! purged artifact resolves `evidence-expired`, because nothing could
    //! reach the `Purged` state without a back door into the state machine.
    //! **Package 2 opened that door properly** — the janitor and the purge
    //! route — so the Retention section below is exactly the test that note
    //! deferred.

    use std::sync::Arc;

    use base64::Engine;
    use tower::ServiceExt;

    use crate::config::{AuthMode, Config, DocIntelConfig, SourceStoreConfig, StoreKind};
    use crate::state::AppState;

    const SECRET: &[u8] = b"evidence-plane-test-secret-32-bytes!!";

    mod document_upload;
    mod shared_loads;
    mod staged_write;
    mod streaming_upload;
    mod verified_commit;

    mod authority_tests {
        include!("authority_tests.rs");
    }

    fn test_config() -> Config {
        Config {
            http_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            ops_addr: "127.0.0.1:0".into(),
            store: StoreKind::Memory,
            database_url: None,
            // Static tokens, NOT Disabled: these tests are ABOUT the
            // authorization behavior, and `Disabled` maps every caller to an
            // unrestricted principal that dominates everything.
            platform: None,
            auth: AuthMode::Static(vec![
                (
                    "rw-token".into(),
                    "tenant-default".into(),
                    crate::config::StaticRole::Rw,
                ),
                (
                    "mgmt-token".into(),
                    "tenant-default".into(),
                    crate::config::StaticRole::Mgmt,
                ),
            ]),
            shutdown_grace_secs: 1,
            token_keys: Default::default(),
            token_secret: Some(SECRET.to_vec()),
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

    async fn state() -> Arc<AppState> {
        AppState::new(test_config()).await.expect("state")
    }

    /// A capability token at `level`, holding `compartments` and `scopes`.
    fn token(level: i32, compartments: &[&str], scopes: &[&str]) -> String {
        munarium_access::issue(
            SECRET,
            "matrix",
            "tenant-default",
            level,
            compartments.iter().map(|s| s.to_string()).collect(),
            scopes.iter().map(|s| s.to_string()).collect(),
            None,
            3600,
            String::new(),
        )
        .expect("issue")
        .0
    }

    fn evidence_token(level: i32, compartments: &[&str]) -> String {
        token(level, compartments, &["evidence"])
    }

    async fn body_json(resp: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    }

    /// The canonical CSV form the manifest below describes.
    pub(crate) const CSV: &str = "region,amount\nEMEA,2770001.00\nAMER,900000.50\n";

    fn sha(bytes: &[u8]) -> String {
        use sha2::Digest;
        format!("sha256:{}", hex::encode(sha2::Sha256::digest(bytes)))
    }

    /// A valid manifest for `CSV`, at the given authorization class.
    pub(crate) fn manifest(level: i32, compartments: &[&str]) -> serde_json::Value {
        let bytes = CSV.as_bytes();
        serde_json::json!({
            "contract_version": munarium_core::evidence::CONTRACT_VERSION.trim(),
            "canon": "canon@1",
            "tenant": "tenant-default",
            "kind": "table",
            "logical_result_hash": format!("sha256:{}", "1".repeat(64)),
            "artifact_hash": sha(bytes),
            "bytes_len": bytes.len(),
            "media_type": "text/csv; charset=utf-8",
            "source": { "source_id": "crm", "source_version": 1, "adapter": "postgres" },
            "versions": { "policy": "policy@3" },
            "schema": { "columns": [
                {"id": "c1", "name": "region", "type": "string", "nullable": false, "key": true},
                {"id": "c2", "name": "amount", "type": "decimal", "nullable": false, "scale": 2}
            ]},
            "identity": { "row_id_rule": "keys", "rows": 2 },
            "completeness": { "truncated": false },
            "snapshot_vector": [{ "source_id": "crm", "replay_level": "sealed_result" }],
            "execution": {
                "started_at": "2026-08-28T10:00:00Z",
                "ended_at": "2026-08-28T10:00:01Z"
            },
            "authorization_class": {
                "access_level": level,
                "compartments": compartments.iter().map(|c| c.to_string()).collect::<Vec<_>>()
            }
        })
    }

    fn seal_body(manifest: serde_json::Value, bytes: Option<&[u8]>) -> axum::body::Body {
        let mut req = serde_json::json!({ "manifest": manifest });
        if let Some(b) = bytes {
            req["bytes_base64"] =
                serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(b));
        }
        axum::body::Body::from(serde_json::to_vec(&req).unwrap())
    }

    fn post_seal(token: &str, body: axum::body::Body) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::post("/v1/evidence")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-munarium-uid", "matrix")
            .body(body)
            .unwrap()
    }

    /// NOTE the uid: it must equal the token's `sub`, or the uid-mismatch
    /// check refuses before authorization is ever consulted. Every token these
    /// tests mint is issued to `matrix`, so every request asserts that uid.
    fn get(path: &str, token: &str) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::get(path)
            .header("authorization", format!("Bearer {token}"))
            .header("x-munarium-uid", "matrix")
            .body(axum::body::Body::empty())
            .unwrap()
    }

    // -----------------------------------------------------------------------
    // Seal
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn an_inline_seal_commits_in_one_round_trip() {
        let rest = crate::rest::router(state().await);
        let resp = rest
            .oneshot(post_seal(
                &evidence_token(5, &["fin"]),
                seal_body(manifest(2, &["fin"]), Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["state"], "committed");
        assert_eq!(body["created"], true);
        assert!(body["evidence_id"].as_str().unwrap().starts_with("ev-"));
        // No grant on the inline path — the whole point is one call.
        assert!(body["grant"].is_null());
    }

    #[tokio::test]
    async fn a_token_without_the_evidence_scope_is_refused() {
        let rest = crate::rest::router(state().await);
        let resp = rest
            .oneshot(post_seal(
                &token(5, &["fin"], &["query"]),
                seal_body(manifest(2, &["fin"]), Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
        let body = body_json(resp).await;
        assert!(
            body["type"].as_str().unwrap().contains("scope-missing"),
            "expected scope-missing, got {body}"
        );
    }

    #[tokio::test]
    async fn a_caller_cannot_seal_above_its_own_clearance() {
        // The forgery this prevents: a low-clearance service minting
        // high-clearance evidence that every later reader would trust.
        let resp = crate::rest::router(state().await)
            .oneshot(post_seal(
                &evidence_token(2, &["fin"]),
                seal_body(manifest(9, &["fin"]), Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);

        // Missing a compartment is the same refusal.
        let resp = crate::rest::router(state().await)
            .oneshot(post_seal(
                &evidence_token(9, &["fin"]),
                seal_body(manifest(2, &["fin", "hr"]), Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn sealing_into_another_tenant_is_refused() {
        let mut m = manifest(2, &["fin"]);
        m["tenant"] = serde_json::Value::String("someone-else".into());
        let resp = crate::rest::router(state().await)
            .oneshot(post_seal(
                &evidence_token(5, &["fin"]),
                seal_body(m, Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
        let body = body_json(resp).await;
        assert!(
            body["detail"].as_str().unwrap().contains("someone-else"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn bytes_that_do_not_match_the_declared_hash_are_refused() {
        let resp = crate::rest::router(state().await)
            .oneshot(post_seal(
                &evidence_token(5, &["fin"]),
                // Right manifest, wrong bytes.
                seal_body(manifest(2, &["fin"]), Some(b"region,amount\nEMEA,1\n")),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
        let body = body_json(resp).await;
        assert!(
            body["type"]
                .as_str()
                .unwrap()
                .contains("evidence-hash-mismatch"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn a_replayed_seal_returns_the_same_id_and_creates_nothing() {
        // The DOMAIN idempotency layer: same logical result, same policy, same
        // class — same seal, with no Idempotency-Key involved at all.
        let st = state().await;
        let tok = evidence_token(5, &["fin"]);

        let first = crate::rest::router(st.clone())
            .oneshot(post_seal(
                &tok,
                seal_body(manifest(2, &["fin"]), Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        let first = body_json(first).await;
        assert_eq!(first["created"], true);

        let second = crate::rest::router(st)
            .oneshot(post_seal(
                &tok,
                seal_body(manifest(2, &["fin"]), Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        let second = body_json(second).await;
        assert_eq!(second["created"], false, "a replay must not create");
        assert_eq!(
            first["evidence_id"], second["evidence_id"],
            "a replay must resolve to the SAME artifact"
        );
    }

    #[tokio::test]
    async fn the_same_result_under_a_different_class_is_a_different_artifact() {
        // Not idempotent across classes, on purpose: otherwise an idempotent
        // re-seal could hand a low-clearance caller an id minted for a
        // high-clearance read.
        let st = state().await;
        let a = body_json(
            crate::rest::router(st.clone())
                .oneshot(post_seal(
                    &evidence_token(9, &["fin", "hr"]),
                    seal_body(manifest(2, &["fin"]), Some(CSV.as_bytes())),
                ))
                .await
                .unwrap(),
        )
        .await;
        let b = body_json(
            crate::rest::router(st)
                .oneshot(post_seal(
                    &evidence_token(9, &["fin", "hr"]),
                    seal_body(manifest(7, &["fin", "hr"]), Some(CSV.as_bytes())),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_ne!(a["evidence_id"], b["evidence_id"]);
    }

    async fn full_seal() -> Vec<u8> {
        let mut csv = CSV.as_bytes().to_vec();
        csv.splice(14..14, std::iter::repeat_n(b'x', 8_388_608 - CSV.len()));
        let mut m = manifest(2, &["fin"]);
        m["bytes_len"] = serde_json::json!(csv.len());
        m["artifact_hash"] = serde_json::json!(sha(&csv));
        let mut body = axum::body::to_bytes(seal_body(m, Some(&csv)), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        let cap = 13_281_964usize;
        assert!(body.len() < cap);
        body.resize(cap, b' ');
        body
    }
    #[tokio::test]
    async fn full_seal_bridge_charges_wire_decoding_and_storage() {
        use axum::http::Request;
        use http_body_util::BodyExt;
        use munarium_proto::mmp::v1 as pb;
        use prost::Message;
        use std::sync::atomic::Ordering;
        let token = evidence_token(5, &["fin"]);
        let state = state().await;
        let cap = 13_281_964usize;
        let message = pb::ServerApiRequest {
            body: full_seal().await,
            ..Default::default()
        }
        .encode_to_vec();
        let mut frame = vec![0];
        frame.extend_from_slice(&(message.len() as u32).to_be_bytes());
        frame.extend_from_slice(&message);
        let req = Request::post("/mmp.v1.ServerApiService/Seal")
            .header("authorization", format!("Bearer {token}"))
            .header("munarium-uid", "matrix")
            .header("content-type", "application/grpc")
            .header("content-length", frame.len())
            .body(tonic::body::BoxBody::new(
                http_body_util::Full::new(bytes::Bytes::from(frame))
                    .map_err(|never| match never {}),
            ))
            .unwrap();
        let svc = pb::server_api_service_server::ServerApiServiceServer::new(
            crate::grpc_api::ServerApiSvc::new(state.clone()),
        )
        .max_decoding_message_size(crate::rest::MAX_SOURCE_BYTES);
        let reply = tower::Layer::layer(
            &crate::middleware::GrpcCaptureLayer {
                state: state.clone(),
            },
            svc,
        )
        .oneshot(req)
        .await
        .unwrap();
        let bytes = reply.into_body().collect().await.unwrap().to_bytes();
        let response = pb::ServerApiResponse::decode(&bytes[5..]).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&response.body).unwrap()["state"],
            "committed"
        );
        let peak = state.memory.peak.load(Ordering::Relaxed);
        eprintln!(
            "full bridge peak {peak}, default pool fits {}",
            1_073_741_824 / peak.max(1)
        );
        assert!(peak >= (message.len() + cap + 2 * cap.div_ceil(4) * 3) as u64);
        assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn larger_seal_one_byte_short_of_the_budget_commits_nothing() {
        let token = evidence_token(5, &["fin"]);
        let body = full_seal().await;
        let mut state = Arc::into_inner(state().await).expect("fixture owns the state");
        let budget = crate::body_budget::Budget::new(None, Some("46486873")).unwrap();
        assert_eq!(budget.limit, 46_486_873);
        state.memory = budget.clone();
        let state = Arc::new(state);
        let response = crate::rest::router(state.clone())
            .oneshot(post_seal(&token, body.clone().into()))
            .await
            .unwrap();
        assert_eq!(response.status(), 503);
        let result = body_json(response).await;
        assert!(result["detail"]
            .as_str()
            .unwrap()
            .contains("request.memory_bytes"));
        assert_eq!(budget.current.load(std::sync::atomic::Ordering::Relaxed), 0);
        let mut state = Arc::into_inner(state).expect("response released state");
        state.memory = crate::body_budget::Budget::new(None, Some("46486874")).unwrap();
        let response = crate::rest::router(Arc::new(state))
            .oneshot(post_seal(&token, body.into()))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(body_json(response).await["created"], true);
    }

    #[tokio::test]
    async fn larger_seal_fits_the_wire_envelope_and_charges_live_copies() {
        use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
        use std::sync::atomic::Ordering::Relaxed;
        let token = evidence_token(5, &["fin"]);
        let mut body = full_seal().await;
        let cap = body.len();
        let state = state().await;
        let router = crate::rest::router(state.clone());
        let resp = router
            .clone()
            .oneshot(post_seal(&token, body.clone().into()))
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(body_json(resp).await["state"], "committed");
        let peak = state.memory.peak.load(Relaxed);
        eprintln!(
            "full seal peak {peak}, default pool fits {}",
            1_073_741_824 / peak.max(1)
        );
        assert_eq!(peak, (2 * cap + 2 * cap.div_ceil(4) * 3) as u64);
        assert_eq!(state.memory.current.load(Relaxed), 0);
        let rpc = crate::grpc_api::ServerApiSvc::new(state.clone());
        for n in [cap, cap + 1] {
            body.resize(n, b' ');
            let mut req = tonic::Request::new(pb::ServerApiRequest {
                body: body.clone(),
                ..Default::default()
            });
            req.metadata_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            req.metadata_mut()
                .insert("munarium-uid", "matrix".parse().unwrap());
            let result = rpc.seal(req).await;
            if n == cap {
                assert_eq!(result.unwrap().into_inner().status, 200);
            } else {
                assert_eq!(result.unwrap_err().code(), tonic::Code::ResourceExhausted);
            }
        }
        let resp = router
            .oneshot(post_seal(&token, body.into()))
            .await
            .unwrap();
        assert_eq!(resp.status(), 413);
        assert!(body_json(resp).await["detail"]
            .as_str()
            .unwrap()
            .contains("13281964"));
    }

    #[tokio::test]
    async fn an_oversized_inline_seal_names_the_grant_flow() {
        let big = vec![b'x'; 8_388_609];
        let mut m = manifest(2, &["fin"]);
        m["artifact_hash"] = serde_json::Value::String(sha(&big));
        m["bytes_len"] = serde_json::Value::from(big.len());
        let resp = crate::rest::router(state().await)
            .oneshot(post_seal(
                &evidence_token(5, &["fin"]),
                seal_body(m, Some(&big)),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
        let body = body_json(resp).await;
        assert!(
            body["detail"].as_str().unwrap().contains("grant flow"),
            "the refusal must say what to do instead: {body}"
        );
        for expected in ["evidence.seal_bytes", "8388608", "8388609"] {
            assert!(
                body["detail"].as_str().unwrap().contains(expected),
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn a_result_that_cannot_name_its_rows_is_refused_at_seal() {
        // canon@1 rule 3, enforced where it can still be acted on.
        let mut m = manifest(2, &["fin"]);
        m["identity"] = serde_json::json!({ "row_id_rule": "position" }); // no order_by
        let resp = crate::rest::router(state().await)
            .oneshot(post_seal(
                &evidence_token(5, &["fin"]),
                seal_body(m, Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
        let body = body_json(resp).await;
        assert!(
            body["detail"].as_str().unwrap().contains("total ordering"),
            "{body}"
        );
    }

    // -----------------------------------------------------------------------
    // The grant flow
    // -----------------------------------------------------------------------

    async fn seal_with_grant(st: &Arc<AppState>, tok: &str) -> (String, String) {
        let body = body_json(
            crate::rest::router(st.clone())
                .oneshot(post_seal(tok, seal_body(manifest(2, &["fin"]), None)))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(body["state"], "pending");
        (
            body["evidence_id"].as_str().unwrap().to_string(),
            body["grant"]["grant_id"].as_str().unwrap().to_string(),
        )
    }

    fn put_bytes(
        id: &str,
        grant: &str,
        tok: &str,
        bytes: &[u8],
    ) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::put(format!("/v1/evidence/{id}/bytes?grant={grant}"))
            .header("authorization", format!("Bearer {tok}"))
            .header("x-munarium-uid", "matrix")
            .body(axum::body::Body::from(bytes.to_vec()))
            .unwrap()
    }

    fn post_commit(id: &str, tok: &str) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::post(format!("/v1/evidence/{id}/commit"))
            .header("authorization", format!("Bearer {tok}"))
            .header("x-munarium-uid", "matrix")
            .body(axum::body::Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn the_grant_flow_seals_bytes_then_commits() {
        let st = state().await;
        let tok = evidence_token(5, &["fin"]);
        let (id, grant) = seal_with_grant(&st, &tok).await;

        // Nothing resolves while pending — a pending artifact is not evidence.
        let resp = crate::rest::router(st.clone())
            .oneshot(get(&format!("/v1/evidence/{id}"), &tok))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);

        let resp = crate::rest::router(st.clone())
            .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NO_CONTENT);

        let resp = crate::rest::router(st.clone())
            .oneshot(post_commit(&id, &tok))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(body_json(resp).await["committed"], true);

        // And now it resolves.
        let resp = crate::rest::router(st)
            .oneshot(get(&format!("/v1/evidence/{id}"), &tok))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    async fn reject_without_bytes(st: &Arc<AppState>, id: &str, grant: &str, tok: &str) {
        for declared in [false, true] {
            let mut request = put_bytes(id, grant, tok, &[]).map(|_| {
                axum::body::Body::from_stream(tokio_stream::iter(std::iter::from_fn(
                    || -> Option<Result<bytes::Bytes, std::io::Error>> {
                        panic!("invalid grant polled the upload")
                    },
                )))
            });
            if declared {
                request
                    .headers_mut()
                    .insert("content-length", "8388608".parse().unwrap());
            }
            let resp = crate::rest::router(st.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
            assert!(body_json(resp)
                .await
                .to_string()
                .contains("evidence-grant-invalid"));
        }
    }

    #[tokio::test]
    async fn expired_grant_is_rejected_before_verification() {
        let fixture = state().await;
        let tok = evidence_token(5, &["fin"]);
        let (id, grant) = seal_with_grant(&fixture, &tok).await;
        let artifact = fixture
            .evidence()
            .get("tenant-default", &id)
            .await
            .unwrap()
            .unwrap();
        let st = state().await;
        st.evidence()
            .register(
                &artifact,
                Some(&munarium_core::evidence::EvidenceGrant {
                    grant_id: grant.clone(),
                    evidence_id: id.clone(),
                    tenant: artifact.tenant.clone(),
                    expires_at: "2001-01-01T00:00:00.000Z".into(),
                    used_at: None,
                }),
            )
            .await
            .unwrap();
        reject_without_bytes(&st, &id, &grant, &tok).await;
    }

    #[tokio::test]
    async fn a_grant_is_single_use() {
        let st = state().await;
        let tok = evidence_token(5, &["fin"]);
        let (id, grant) = seal_with_grant(&st, &tok).await;

        let first = crate::rest::router(st.clone())
            .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
            .await
            .unwrap();
        assert_eq!(first.status(), axum::http::StatusCode::NO_CONTENT);

        reject_without_bytes(&st, &id, &grant, &tok).await;
        let second = crate::rest::router(st)
            .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
            .await
            .unwrap();
        assert_eq!(
            second.status(),
            axum::http::StatusCode::FORBIDDEN,
            "a spent grant must not work twice"
        );
    }

    #[tokio::test]
    async fn corrupt_bytes_do_not_burn_the_grant() {
        // Verification runs BEFORE the grant is spent, so a client-side error
        // stays recoverable instead of becoming permanent.
        let st = state().await;
        let tok = evidence_token(5, &["fin"]);
        let (id, grant) = seal_with_grant(&st, &tok).await;

        let bad = crate::rest::router(st.clone())
            .oneshot(put_bytes(&id, &grant, &tok, b"not the bytes"))
            .await
            .unwrap();
        assert_eq!(bad.status(), axum::http::StatusCode::CONFLICT);

        let good = crate::rest::router(st)
            .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
            .await
            .unwrap();
        assert_eq!(
            good.status(),
            axum::http::StatusCode::NO_CONTENT,
            "the grant must still be usable after a rejected upload"
        );
    }

    #[tokio::test]
    async fn a_grant_for_another_artifact_is_refused() {
        let st = state().await;
        let tok = evidence_token(5, &["fin"]);
        let (id_a, _grant_a) = seal_with_grant(&st, &tok).await;

        // A second artifact, distinguished by its logical hash.
        let mut m = manifest(2, &["fin"]);
        m["logical_result_hash"] = serde_json::Value::String(format!("sha256:{}", "2".repeat(64)));
        let b = body_json(
            crate::rest::router(st.clone())
                .oneshot(post_seal(&tok, seal_body(m, None)))
                .await
                .unwrap(),
        )
        .await;
        let grant_b = b["grant"]["grant_id"].as_str().unwrap();

        let resp = crate::rest::router(st)
            .oneshot(put_bytes(&id_a, grant_b, &tok, CSV.as_bytes()))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn committing_without_bytes_is_refused() {
        let st = state().await;
        let tok = evidence_token(5, &["fin"]);
        let (id, _grant) = seal_with_grant(&st, &tok).await;
        let resp = crate::rest::router(st)
            .oneshot(post_commit(&id, &tok))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn a_replayed_commit_reports_it_rather_than_restamping() {
        let st = state().await;
        let tok = evidence_token(5, &["fin"]);
        let (id, grant) = seal_with_grant(&st, &tok).await;
        crate::rest::router(st.clone())
            .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
            .await
            .unwrap();

        let first = body_json(
            crate::rest::router(st.clone())
                .oneshot(post_commit(&id, &tok))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(first["committed"], true);

        let second = body_json(
            crate::rest::router(st)
                .oneshot(post_commit(&id, &tok))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            second["committed"], false,
            "a replayed commit must be visible, not silent — otherwise the retention \
             clock is restartable by anyone who can replay it"
        );
    }

    // -----------------------------------------------------------------------
    // Resolution
    // -----------------------------------------------------------------------

    async fn seal_inline(st: &Arc<AppState>, level: i32, compartments: &[&str]) -> String {
        let tok = evidence_token(9, &["fin", "hr"]);
        let body = body_json(
            crate::rest::router(st.clone())
                .oneshot(post_seal(
                    &tok,
                    seal_body(manifest(level, compartments), Some(CSV.as_bytes())),
                ))
                .await
                .unwrap(),
        )
        .await;
        body["evidence_id"]
            .as_str()
            .unwrap_or_else(|| panic!("seal failed: {body}"))
            .to_string()
    }

    #[tokio::test]
    async fn the_manifest_reads_back_with_its_assigned_id() {
        let st = state().await;
        let id = seal_inline(&st, 2, &["fin"]).await;
        let resp = crate::rest::router(st)
            .oneshot(get(
                &format!("/v1/evidence/{id}"),
                &evidence_token(5, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["evidence_id"], serde_json::json!(id));
        assert_eq!(body["canon"], "canon@1");
        // The declared hashes survive verbatim — they ARE the identity.
        assert_eq!(body["artifact_hash"], sha(CSV.as_bytes()));
    }

    #[tokio::test]
    async fn an_under_cleared_session_cannot_resolve() {
        let st = state().await;
        let id = seal_inline(&st, 7, &["fin"]).await;

        // Level too low.
        let resp = crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id}"),
                &evidence_token(3, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
        let body = body_json(resp).await;
        // The refusal must not describe the artifact: learning "this exists
        // and is above you" is itself a disclosure.
        let detail = body["detail"].as_str().unwrap();
        assert!(!detail.contains('7'), "the class must not leak: {detail}");
        assert!(
            !detail.contains("crm"),
            "the source must not leak: {detail}"
        );

        // Missing a compartment.
        let id = seal_inline(&st, 2, &["fin", "hr"]).await;
        let resp = crate::rest::router(st)
            .oneshot(get(
                &format!("/v1/evidence/{id}"),
                &evidence_token(9, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn an_unknown_id_is_not_found() {
        let resp = crate::rest::router(state().await)
            .oneshot(get("/v1/evidence/ev-nope", &evidence_token(9, &["fin"])))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn evidence_rows_distinguish_null_from_empty_text() {
        let files: [&[u8]; 2] = [
            b"\"region\",\"note\",\"label\"\n\"EMEA\",,\"\"\n",
            b"region,note,label\nEMEA,,\"\"\n",
        ];
        for csv in files {
            let router = crate::rest::router(state().await);
            let tok = evidence_token(5, &["fin"]);
            let mut m = manifest(2, &["fin"]);
            m["bytes_len"] = serde_json::json!(csv.len());
            m["artifact_hash"] = serde_json::json!(sha(csv));
            m["schema"]["columns"] = serde_json::json!([
                {"id": "c1", "name": "region", "type": "string", "nullable": false, "key": true},
                {"id": "c2", "name": "note", "type": "string", "nullable": true},
                {"id": "c3", "name": "label", "type": "string", "nullable": false}
            ]);
            m["identity"]["rows"] = serde_json::json!(1);
            let seal = router
                .clone()
                .oneshot(post_seal(&tok, seal_body(m, Some(csv))))
                .await
                .unwrap();
            assert_eq!(seal.status(), axum::http::StatusCode::OK);
            let sealed = body_json(seal).await;
            let id = sealed["evidence_id"].as_str().unwrap();

            let page = router
                .oneshot(get(&format!("/v1/evidence/{id}/rows"), &tok))
                .await
                .unwrap();
            assert_eq!(page.status(), axum::http::StatusCode::OK);
            assert_eq!(
                body_json(page).await["rows"],
                serde_json::json!([{"region": "EMEA", "note": null, "label": ""}])
            );
        }
    }

    #[tokio::test]
    async fn evidence_rows_preserve_one_column_null_and_multiline_quoted_values() {
        let st = state().await;
        let router = crate::rest::router(st.clone());
        let tok = evidence_token(5, &["fin"]);
        let csv = b"\"text\"\n\n\"\"\n\"line 1\nline \"\"2\"\"\"\nplain";
        let mut m = manifest(2, &["fin"]);
        m["bytes_len"] = serde_json::json!(csv.len());
        m["artifact_hash"] = serde_json::json!(sha(csv));
        m["schema"]["columns"] = serde_json::json!([
            {"id": "c1", "name": "text", "type": "string", "nullable": true}
        ]);
        m["identity"] = serde_json::json!({
            "row_id_rule": "position",
            "order_by": ["c1"],
            "rows": 4
        });
        let seal = router
            .clone()
            .oneshot(post_seal(&tok, seal_body(m, Some(csv))))
            .await
            .unwrap();
        assert_eq!(seal.status(), axum::http::StatusCode::OK);
        let sealed = body_json(seal).await;
        let id = sealed["evidence_id"].as_str().unwrap();

        let page = router
            .clone()
            .oneshot(get(&format!("/v1/evidence/{id}/rows"), &tok))
            .await
            .unwrap();
        assert_eq!(page.status(), axum::http::StatusCode::OK);
        let body = body_json(page).await;
        assert_eq!(body["total"], 4);
        assert_eq!(body["has_more"], false);
        assert_eq!(
            body["rows"],
            serde_json::json!([
                {"text": null},
                {"text": ""},
                {"text": "line 1\nline \"2\""},
                {"text": "plain"}
            ])
        );

        let first = router
            .clone()
            .oneshot(get(&format!("/v1/evidence/{id}/rows?from=0&limit=2"), &tok))
            .await
            .unwrap();
        assert_eq!(first.status(), axum::http::StatusCode::OK);
        let first_body = body_json(first).await;
        assert_eq!(first_body["total"], 4);
        assert_eq!(first_body["has_more"], true);
        assert_eq!(
            first_body["rows"],
            serde_json::json!([{"text": null}, {"text": ""}])
        );

        let second = router
            .oneshot(get(&format!("/v1/evidence/{id}/rows?from=2&limit=2"), &tok))
            .await
            .unwrap();
        assert_eq!(second.status(), axum::http::StatusCode::OK);
        let second_body = body_json(second).await;
        assert_eq!(second_body["total"], 4);
        assert_eq!(second_body["has_more"], false);
        assert_eq!(
            second_body["rows"],
            serde_json::json!([{"text": "line 1\nline \"2\""}, {"text": "plain"}])
        );

        let reader = token(5, &["fin"], &["mcp", "evidence_read"]);
        let req = get(&format!("/v1/evidence/{id}/rows"), &reader);
        let first_projection =
            crate::mcp_tools::evidence_projection_for_test(st.clone(), req.headers(), id, 0).await;
        let mut expected = first_body;
        expected["next_cursor"] = serde_json::json!(2);
        assert_eq!(first_projection, expected);
        let second_projection =
            crate::mcp_tools::evidence_projection_for_test(st.clone(), req.headers(), id, 2).await;
        let mut expected = second_body;
        expected["next_cursor"] = serde_json::Value::Null;
        assert_eq!(second_projection, expected);

        // The bridge returns the same JSON page from this exact sealed table.
        let bridge = crate::grpc_api::ServerApiSvc::new(st);
        let mut request = tonic::Request::new(munarium_proto::mmp::v1::ServerApiRequest {
            path_parameters: [("evidence_id".into(), id.into())].into_iter().collect(),
            ..Default::default()
        });
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {reader}").parse().unwrap());
        request
            .metadata_mut()
            .insert("munarium-uid", "matrix".parse().unwrap());
        use munarium_proto::mmp::v1::server_api_service_server::ServerApiService;
        let response = bridge.get_rows(request).await.unwrap().into_inner();
        assert_eq!(response.status, 200);
        let bridge_page: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(bridge_page, body);
    }

    #[tokio::test]
    async fn evidence_rows_refuse_malformed_sealed_csv() {
        let fixtures: [(&str, &[u8]); 6] = [
            ("short row", b"region,amount\nAMER,2\nEMEA\n"),
            ("long row", b"region,amount\nEMEA,1,extra\n"),
            ("wrong header width", b"region\nEMEA,1\n"),
            ("open quote", b"region,amount\n\"EMEA,1\n"),
            ("invalid UTF-8", b"region,amount\n\xff,1\n"),
            ("duplicate names", b"region,amount\nEMEA,1\n"),
        ];
        let mut observed = Vec::new();
        for (case, csv) in fixtures {
            let router = crate::rest::router(state().await);
            let tok = evidence_token(5, &["fin"]);
            let mut m = manifest(2, &["fin"]);
            m["bytes_len"] = serde_json::json!(csv.len());
            m["artifact_hash"] = serde_json::json!(sha(csv));
            m["identity"]["rows"] = serde_json::json!(1);
            if case == "duplicate names" {
                m["schema"]["columns"][1]["name"] = serde_json::json!("region");
            }

            let seal = router
                .clone()
                .oneshot(post_seal(&tok, seal_body(m, Some(csv))))
                .await
                .unwrap();
            assert_eq!(seal.status(), axum::http::StatusCode::OK, "{case}");
            let sealed = body_json(seal).await;
            let id = sealed["evidence_id"].as_str().unwrap();
            let page = router
                .oneshot(get(&format!("/v1/evidence/{id}/rows?limit=1"), &tok))
                .await
                .unwrap();
            let status = page.status().as_u16();
            let problem = body_json(page).await;
            let slug = problem["type"]
                .as_str()
                .and_then(|url| url.rsplit('/').next())
                .unwrap_or_default()
                .to_string();
            observed.push((case, status, slug));
        }

        let expected = fixtures.map(|(case, _)| (case, 422_u16, "evidence-malformed".to_string()));
        assert_eq!(observed, expected);
    }

    #[tokio::test]
    async fn evidence_rows_verify_bytes_reuse_cache_and_recheck_access() {
        let st = state().await;
        let tok = evidence_token(5, &["fin"]);

        // 1. Read-time byte verification fails closed with 409 evidence-hash-mismatch
        // when stored bytes no longer match the sealed manifest hash and length.
        let id_bad = seal_inline(&st, 2, &["fin"]).await;
        let digest = sha(CSV.as_bytes());
        let bare_hash = digest.strip_prefix("sha256:").unwrap();
        let bad_key = munarium_core::sources::SourceKey::new(
            "tenant-default",
            &format!("evidence/{id_bad}"),
            bare_hash,
        )
        .unwrap();
        st.source_store()
            .put(
                &bad_key,
                munarium_core::evidence::MEDIA_TYPE_CSV,
                b"region,amount\nALTERED,9.99\n",
            )
            .await
            .unwrap();
        let bad_resp = crate::rest::router(st.clone())
            .oneshot(get(&format!("/v1/evidence/{id_bad}/rows"), &tok))
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), axum::http::StatusCode::CONFLICT);
        let bad_body = body_json(bad_resp).await;
        assert!(
            bad_body["type"]
                .as_str()
                .unwrap_or_default()
                .ends_with("/evidence-hash-mismatch"),
            "expected evidence-hash-mismatch, got {bad_body}"
        );

        // 2. Second page reuses the verified table cache without re-reading the blob.
        let mut cached_manifest = manifest(2, &["fin"]);
        cached_manifest["logical_result_hash"] =
            serde_json::Value::String(format!("sha256:{}", "2".repeat(64)));
        let seal_cached = crate::rest::router(st.clone())
            .oneshot(post_seal(
                &evidence_token(9, &["fin", "hr"]),
                seal_body(cached_manifest, Some(CSV.as_bytes())),
            ))
            .await
            .unwrap();
        assert_eq!(seal_cached.status(), axum::http::StatusCode::OK);
        let id_cached = body_json(seal_cached).await["evidence_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ne!(id_cached, id_bad);
        let first = crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id_cached}/rows?from=0&limit=1"),
                &tok,
            ))
            .await
            .unwrap();
        assert_eq!(first.status(), axum::http::StatusCode::OK);
        let first_body = body_json(first).await;
        assert_eq!(first_body["total"], 2);
        assert_eq!(first_body["has_more"], true);
        assert_eq!(first_body["rows"][0]["region"], "EMEA");

        let cached_key = munarium_core::sources::SourceKey::new(
            "tenant-default",
            &format!("evidence/{id_cached}"),
            bare_hash,
        )
        .unwrap();
        st.source_store().delete(&cached_key).await.unwrap();

        let second = crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id_cached}/rows?from=1&limit=1"),
                &tok,
            ))
            .await
            .unwrap();
        assert_eq!(second.status(), axum::http::StatusCode::OK);
        let second_body = body_json(second).await;
        assert_eq!(second_body["total"], 2);
        assert_eq!(second_body["has_more"], false);
        assert_eq!(second_body["rows"][0]["region"], "AMER");

        // 3. Access is still checked on every page when cached: lower clearance,
        // expired credential, and purged artifact are all refused, and accesses are audited.
        let lower = crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id_cached}/rows?from=1&limit=1"),
                &evidence_token(1, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(lower.status(), axum::http::StatusCode::FORBIDDEN);

        let now = chrono::Utc::now().timestamp();
        let expired_tok = munarium_access::mint(
            SECRET,
            &munarium_access::AccessClaims {
                sub: "matrix".into(),
                ten: "tenant-default".into(),
                lvl: 5,
                cmp: vec!["fin".into()],
                scopes: vec!["evidence".into()],
                rb: None,
                mcp_sets: None,
                jti: "tok-expired-page".into(),
                iat: now - 7200,
                exp: now - 60,
            },
        )
        .unwrap();
        let expired_resp = crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id_cached}/rows?from=1&limit=1"),
                &expired_tok,
            ))
            .await
            .unwrap();
        assert_eq!(expired_resp.status(), axum::http::StatusCode::UNAUTHORIZED);

        let purge_resp = crate::rest::router(st.clone())
            .oneshot(
                mgmt(&format!("/v1/evidence/{id_cached}"), "DELETE")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(purge_resp.status(), axum::http::StatusCode::OK);

        let after_purge = crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id_cached}/rows?from=1&limit=1"),
                &tok,
            ))
            .await
            .unwrap();
        assert_eq!(after_purge.status(), axum::http::StatusCode::GONE);

        let audit_resp = crate::rest::router(st)
            .oneshot(
                mgmt(&format!("/v1/evidence/{id_cached}/accesses"), "GET")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(audit_resp.status(), axum::http::StatusCode::OK);
        let audit_body = body_json(audit_resp).await;
        let outcomes: Vec<&str> = audit_body["accesses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["outcome"].as_str().unwrap())
            .collect();
        // Newest first: purged read ("expired"), lower-clearance read ("denied"),
        // cached page 2 ("ok"), initial page 1 ("ok").
        assert_eq!(outcomes, vec!["expired", "denied", "ok", "ok"]);
    }

    #[tokio::test]
    async fn evidence_rows_serve_up_to_ten_thousand_on_request() {
        let router = crate::rest::router(state().await);
        let tok = evidence_token(5, &["fin"]);
        let csv = format!("region,amount\n{}", "EMEA,1.00\n".repeat(10_001));
        let mut m = manifest(2, &["fin"]);
        m["bytes_len"] = serde_json::json!(csv.len());
        m["artifact_hash"] = serde_json::json!(sha(csv.as_bytes()));
        m["identity"]["rows"] = serde_json::json!(10_001);

        let seal = router
            .clone()
            .oneshot(post_seal(&tok, seal_body(m, Some(csv.as_bytes()))))
            .await
            .unwrap();
        assert_eq!(seal.status(), axum::http::StatusCode::OK);
        let sealed = body_json(seal).await;
        let id = sealed["evidence_id"].as_str().unwrap();

        let mut lengths = Vec::new();
        for query in ["", "?limit=10000", "?limit=10001"] {
            let page = router
                .clone()
                .oneshot(get(&format!("/v1/evidence/{id}/rows{query}"), &tok))
                .await
                .unwrap();
            assert_eq!(page.status(), axum::http::StatusCode::OK);
            let body = body_json(page).await;
            assert_eq!(body["total"], 10_001);
            assert_eq!(body["has_more"], true);
            lengths.push(body["rows"].as_array().unwrap().len());
        }
        assert_eq!(lengths, [100, 10_000, 10_000]);
    }

    #[tokio::test]
    async fn evidence_rows_match_across_rest_and_grpc_bridge_with_reordered_header() {
        use munarium_proto::mmp::v1 as pb;
        use pb::server_api_service_server::ServerApiService;
        use tonic_types::StatusExt;

        let st = state().await;
        let tok = evidence_token(5, &["fin"]);
        // Header names are reordered relative to the manifest
        // schema, with the same width (3). Cells mix quoted canonical rows,
        // unquoted rows, NULL (unquoted empty), empty string (""), multiline
        // quoted text with doubled quotes, and a decimal string.
        let csv = concat!(
            "\"note\",\"region\",\"amount\"\r\n",
            "\"EMEA\",\"2770001.00\",\"line 1\n\"\"quoted\"\"\"\r\n",
            "AMER,,\"\"\n",
            "APAC,0.00,\n",
        )
        .as_bytes();
        let mut m = manifest(2, &["fin"]);
        m["bytes_len"] = serde_json::json!(csv.len());
        m["artifact_hash"] = serde_json::json!(sha(csv));
        m["schema"]["columns"] = serde_json::json!([
            {"id": "c1", "name": "region", "type": "string", "nullable": false, "key": true},
            {"id": "c2", "name": "amount", "type": "decimal", "nullable": true, "scale": 2},
            {"id": "c3", "name": "note", "type": "string", "nullable": true}
        ]);
        m["identity"]["rows"] = serde_json::json!(3);

        let seal = crate::rest::router(st.clone())
            .oneshot(post_seal(&tok, seal_body(m, Some(csv))))
            .await
            .unwrap();
        assert_eq!(seal.status(), axum::http::StatusCode::OK);
        let id = body_json(seal).await["evidence_id"]
            .as_str()
            .unwrap()
            .to_string();

        let expected_rows = serde_json::json!([
            {"region": "EMEA", "amount": "2770001.00", "note": "line 1\n\"quoted\""},
            {"region": "AMER", "amount": null, "note": ""},
            {"region": "APAC", "amount": "0.00", "note": null}
        ]);

        let rest_resp = crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id}/rows?from=0&limit=10"),
                &tok,
            ))
            .await
            .unwrap();
        assert_eq!(rest_resp.status(), axum::http::StatusCode::OK);
        let rest_body = body_json(rest_resp).await;
        assert_eq!(rest_body["total"], 3);
        assert_eq!(rest_body["has_more"], false);
        assert_eq!(rest_body["rows"], expected_rows);

        // gRPC full-API bridge returns identical JSON bytes and cell values.
        let bridge = crate::grpc_api::ServerApiSvc::new(st.clone());
        let mut grpc_req = tonic::Request::new(pb::ServerApiRequest {
            path_parameters: [("evidence_id".into(), id.clone())].into_iter().collect(),
            query_parameters: vec![
                pb::ServerApiParameter {
                    name: "from".into(),
                    value: "0".into(),
                },
                pb::ServerApiParameter {
                    name: "limit".into(),
                    value: "10".into(),
                },
            ],
            ..Default::default()
        });
        grpc_req
            .metadata_mut()
            .insert("authorization", format!("Bearer {tok}").parse().unwrap());
        grpc_req
            .metadata_mut()
            .insert("munarium-uid", "matrix".parse().unwrap());
        let grpc_resp = bridge.get_rows(grpc_req).await.unwrap().into_inner();
        assert_eq!(grpc_resp.status, 200);
        let grpc_body: serde_json::Value = serde_json::from_slice(&grpc_resp.body).unwrap();
        assert_eq!(grpc_body, rest_body);

        // Bridge error mapping: 422 evidence-malformed -> InvalidArgument.
        let bad_csv = b"region,amount\nEMEA\n";
        let mut bad_m = manifest(2, &["fin"]);
        bad_m["logical_result_hash"] =
            serde_json::Value::String(format!("sha256:{}", "3".repeat(64)));
        bad_m["bytes_len"] = serde_json::json!(bad_csv.len());
        bad_m["artifact_hash"] = serde_json::json!(sha(bad_csv));
        bad_m["identity"]["rows"] = serde_json::json!(1);
        let bad_seal = crate::rest::router(st.clone())
            .oneshot(post_seal(&tok, seal_body(bad_m, Some(bad_csv))))
            .await
            .unwrap();
        assert_eq!(bad_seal.status(), axum::http::StatusCode::OK);
        let bad_id = body_json(bad_seal).await["evidence_id"]
            .as_str()
            .unwrap()
            .to_string();

        let mut bad_grpc_req = tonic::Request::new(pb::ServerApiRequest {
            path_parameters: [("evidence_id".into(), bad_id)].into_iter().collect(),
            ..Default::default()
        });
        bad_grpc_req
            .metadata_mut()
            .insert("authorization", format!("Bearer {tok}").parse().unwrap());
        bad_grpc_req
            .metadata_mut()
            .insert("munarium-uid", "matrix".parse().unwrap());
        let err = bridge.get_rows(bad_grpc_req).await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
        let info = err
            .get_error_details()
            .error_info()
            .expect("ErrorInfo detail")
            .clone();
        assert_eq!(info.reason, "evidence-malformed");

        // Bridge error mapping: 409 evidence-hash-mismatch preserves Aborted.
        let mut hash_m = manifest(2, &["fin"]);
        hash_m["logical_result_hash"] =
            serde_json::Value::String(format!("sha256:{}", "4".repeat(64)));
        let hash_seal = crate::rest::router(st.clone())
            .oneshot(post_seal(&tok, seal_body(hash_m, Some(CSV.as_bytes()))))
            .await
            .unwrap();
        assert_eq!(hash_seal.status(), axum::http::StatusCode::OK);
        let hash_id = body_json(hash_seal).await["evidence_id"]
            .as_str()
            .unwrap()
            .to_string();
        let digest = sha(CSV.as_bytes());
        let key = munarium_core::sources::SourceKey::new(
            "tenant-default",
            &format!("evidence/{hash_id}"),
            digest.strip_prefix("sha256:").unwrap(),
        )
        .unwrap();
        st.source_store()
            .put(
                &key,
                munarium_core::evidence::MEDIA_TYPE_CSV,
                b"region,amount\nOTHER,1.00\n",
            )
            .await
            .unwrap();
        let mut hash_grpc_req = tonic::Request::new(pb::ServerApiRequest {
            path_parameters: [("evidence_id".into(), hash_id)].into_iter().collect(),
            ..Default::default()
        });
        hash_grpc_req
            .metadata_mut()
            .insert("authorization", format!("Bearer {tok}").parse().unwrap());
        hash_grpc_req
            .metadata_mut()
            .insert("munarium-uid", "matrix".parse().unwrap());
        let hash_err = bridge.get_rows(hash_grpc_req).await.unwrap_err();
        assert_eq!(hash_err.code(), tonic::Code::Aborted);
        let hash_info = hash_err
            .get_error_details()
            .error_info()
            .expect("ErrorInfo detail")
            .clone();
        assert_eq!(hash_info.reason, "evidence-hash-mismatch");

        // Access-audit route keeps its independent 100 default / 1000 cap.
        assert_eq!(munarium_core::evidence::DEFAULT_ACCESSES_LIMIT, 100);
        assert_eq!(munarium_core::evidence::MAX_ACCESSES_LIMIT, 1000);
        for _ in 0..1005 {
            st.evidence()
                .record_access(&munarium_core::evidence::EvidenceAccess {
                    evidence_id: id.clone(),
                    tenant: "tenant-default".into(),
                    uid: "matrix".into(),
                    kind: "rows".into(),
                    row_from: Some(0),
                    row_limit: Some(1),
                    outcome: "ok".into(),
                    at: "2026-12-27T00:00:00Z".into(),
                    mcp_invocation_id: None,
                })
                .await
                .unwrap();
        }
        let default_accesses = body_json(
            crate::rest::router(st.clone())
                .oneshot(
                    mgmt(&format!("/v1/evidence/{id}/accesses"), "GET")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(default_accesses["accesses"].as_array().unwrap().len(), 100);
        let capped_accesses = body_json(
            crate::rest::router(st)
                .oneshot(
                    mgmt(&format!("/v1/evidence/{id}/accesses?limit=5000"), "GET")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(capped_accesses["accesses"].as_array().unwrap().len(), 1000);
    }

    /// UX13: every audited read names the MCP call that made it, refused reads
    /// included. A native REST or gRPC read names none, and the invocation id
    /// never comes from the wire.
    #[tokio::test]
    async fn an_evidence_access_names_the_mcp_call_that_made_it() {
        use munarium_proto::mmp::v1::{
            server_api_service_server::ServerApiService, ServerApiRequest,
        };
        let st = state().await;
        let id = seal_inline(&st, 2, &["fin"]).await;
        let reader = token(5, &["fin"], &["mcp", "evidence_read"]);
        let below = token(1, &[], &["mcp", "evidence_read"]);
        let path = format!("/v1/evidence/{id}/rows");

        for (tok, invocation, input, status) in [
            (
                &reader,
                "mci-manifest",
                serde_json::json!({"evidence_id": id}),
                200,
            ),
            (
                &reader,
                "mci-rows",
                serde_json::json!({"evidence_id": id, "rows": {"cursor": 0, "limit": 2}}),
                200,
            ),
            (
                &below,
                "mci-refused",
                serde_json::json!({"evidence_id": id, "rows": {}}),
                403,
            ),
        ] {
            let headers = get(&path, tok).headers().clone();
            assert_eq!(
                crate::mcp_tools::evidence_dispatch_for_test(
                    st.clone(),
                    &headers,
                    invocation,
                    input,
                    crate::mcp::Revision::Modern,
                    &serde_json::json!(1),
                )
                .await
                .0
                .http_status,
                Some(status),
                "{invocation}"
            );
        }

        let mut native = get(&path, &reader);
        native
            .headers_mut()
            .insert("mcp-invocation-id", "mci-from-the-wire".parse().unwrap());
        let native = crate::rest::router(st.clone())
            .oneshot(native)
            .await
            .unwrap();
        assert_eq!(native.status(), axum::http::StatusCode::OK);
        let mut bridge = tonic::Request::new(ServerApiRequest {
            path_parameters: [("evidence_id".into(), id.clone())].into_iter().collect(),
            ..Default::default()
        });
        bridge
            .metadata_mut()
            .insert("authorization", format!("Bearer {reader}").parse().unwrap());
        bridge
            .metadata_mut()
            .insert("munarium-uid", "matrix".parse().unwrap());
        crate::grpc_api::ServerApiSvc::new(st.clone())
            .get_rows(bridge)
            .await
            .unwrap();

        let mut accesses = st
            .evidence()
            .accesses("tenant-default", &id, 10)
            .await
            .unwrap();
        accesses.reverse(); // oldest first
        let linked: Vec<_> = accesses
            .iter()
            .map(|a| {
                let link = serde_json::to_value(a).unwrap()["mcp_invocation_id"].clone();
                (a.kind.as_str(), a.outcome.as_str(), link)
            })
            .collect();
        assert_eq!(
            linked,
            [
                ("manifest", "ok", serde_json::json!("mci-manifest")),
                ("rows", "ok", serde_json::json!("mci-rows")),
                ("rows", "denied", serde_json::json!("mci-refused")),
                ("rows", "ok", serde_json::Value::Null),
                ("rows", "ok", serde_json::Value::Null),
            ]
        );
    }

    /// UX13: the recorded outcome carries the table's verified row total only
    /// when a row page fit in the response. A page over the reply
    /// bound is still `completed`, so the outcome alone cannot tell them apart.
    #[tokio::test]
    async fn only_a_delivered_row_page_records_the_verified_table_rows() {
        let with_bound = |result_max_bytes| async move {
            AppState::new_with_mcp(
                test_config(),
                crate::mcp::McpSettings {
                    enabled: true,
                    result_max_bytes,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        };
        let default = crate::mcp::DEFAULT_RESULT_MAX_BYTES;
        let reader = token(5, &["fin"], &["mcp", "evidence_read"]);
        let below = token(1, &[], &["mcp", "evidence_read"]);
        let one_row = serde_json::json!({"cursor": 1, "limit": 1});
        let past_end = serde_json::json!({"cursor": 9, "limit": 1});

        // The manifest declares 7 rows; the sealed file holds 2.
        for (case, bound, tok, rows, outcome, status, table_rows) in [
            (
                "page",
                default,
                &reader,
                Some(&one_row),
                "completed",
                200,
                Some(2),
            ),
            (
                "page past the end",
                default,
                &reader,
                Some(&past_end),
                "completed",
                200,
                Some(2),
            ),
            ("manifest", default, &reader, None, "completed", 200, None),
            (
                "refused",
                default,
                &below,
                Some(&one_row),
                "refused",
                403,
                None,
            ),
            // Over the bound once wrapped as a tool result, and over it in the
            // native body already.
            (
                "oversized result",
                1_100,
                &reader,
                Some(&one_row),
                "completed",
                200,
                None,
            ),
            (
                "oversized body",
                16,
                &reader,
                Some(&one_row),
                "completed",
                200,
                None,
            ),
        ] {
            let st = with_bound(bound).await;
            let mut declared = manifest(2, &["fin"]);
            declared["identity"]["rows"] = serde_json::json!(7);
            let sealed = body_json(
                crate::rest::router(st.clone())
                    .oneshot(post_seal(
                        &evidence_token(5, &["fin"]),
                        seal_body(declared, Some(CSV.as_bytes())),
                    ))
                    .await
                    .unwrap(),
            )
            .await;
            let mut input = serde_json::json!({"evidence_id": sealed["evidence_id"]});
            if let Some(rows) = rows {
                input["rows"] = rows.clone();
            }
            let headers = get("/mcp", tok).headers().clone();
            let (recorded, _) = crate::mcp_tools::evidence_dispatch_for_test(
                st,
                &headers,
                "mci-bound",
                input,
                crate::mcp::Revision::Modern,
                &serde_json::json!(1),
            )
            .await;
            assert_eq!(recorded.outcome, outcome, "{case}");
            assert_eq!(recorded.http_status, Some(status), "{case}");
            assert_eq!(recorded.evidence_table_rows, table_rows, "{case}");
        }
    }

    #[tokio::test]
    async fn evidence_page_counts_only_when_the_final_rpc_reply_fits() {
        use crate::mcp::{McpSettings, Revision};
        let st = AppState::new_with_mcp(
            test_config(),
            McpSettings {
                enabled: true,
                result_max_bytes: 4096,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let id = seal_inline(&st, 2, &["fin"]).await;
        let reader = token(5, &["fin"], &["mcp", "evidence_read"]);
        let headers = get("/mcp", &reader).headers().clone();
        let input = serde_json::json!({"evidence_id": id, "rows": {"cursor": 0, "limit": 2}});
        for revision in [Revision::Legacy, Revision::Modern] {
            let dispatch = |rpc_id| {
                let st = st.clone();
                let headers = headers.clone();
                let input = input.clone();
                async move {
                    crate::mcp_tools::evidence_dispatch_for_test(
                        st,
                        &headers,
                        "mci-final",
                        input,
                        revision,
                        &rpc_id,
                    )
                    .await
                }
            };
            let (record, reply) = dispatch(serde_json::json!("")).await;
            assert_eq!(record.evidence_table_rows, Some(2));
            assert!(!reply.too_large);
            let room = 4096 - reply.bytes.len();
            let (record, reply) = dispatch(serde_json::json!("a".repeat(room))).await;
            assert_eq!(reply.bytes.len(), 4096);
            assert!(!reply.too_large);
            assert_eq!(record.evidence_table_rows, Some(2));

            // A newline takes two bytes in JSON, putting the reply one byte over.
            let (record, reply) = dispatch(serde_json::json!("a".repeat(room - 1) + "\n")).await;
            assert!(reply.too_large);
            assert_eq!(reply.body["error"]["code"], -32600);
            assert_eq!(record.outcome, "completed");
            assert!(record.result_too_large);
            assert_eq!(record.evidence_table_rows, None);
        }
    }

    #[tokio::test]
    async fn rows_are_served_paginated_and_capped() {
        let st = state().await;
        let id = seal_inline(&st, 2, &["fin"]).await;
        let tok = evidence_token(5, &["fin"]);

        let body = body_json(
            crate::rest::router(st.clone())
                .oneshot(get(&format!("/v1/evidence/{id}/rows"), &tok))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(body["total"], 2);
        assert_eq!(body["has_more"], false);
        let rows = body["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        // Column NAMES come from the manifest schema, not the CSV header.
        assert_eq!(rows[0]["region"], "EMEA");
        // The decimal survives as a string at its declared scale — the entire
        // reason the contract forbids JSON numbers for decimals.
        assert_eq!(rows[0]["amount"], "2770001.00");
        assert_eq!(rows[1]["amount"], "900000.50");

        // Paging.
        let body = body_json(
            crate::rest::router(st)
                .oneshot(get(&format!("/v1/evidence/{id}/rows?from=0&limit=1"), &tok))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(body["rows"].as_array().unwrap().len(), 1);
        assert_eq!(body["has_more"], true);
    }

    #[tokio::test]
    async fn an_under_cleared_session_cannot_read_rows_either() {
        let st = state().await;
        let id = seal_inline(&st, 7, &["fin"]).await;
        let resp = crate::rest::router(st)
            .oneshot(get(
                &format!("/v1/evidence/{id}/rows"),
                &evidence_token(3, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn evidence_replays_after_the_source_would_have_changed() {
        // G1 in one test: seal, then read the exact rows back, repeatedly.
        // Nothing about the source is consulted on the read path — that is
        // what "replay" means here.
        let st = state().await;
        let id = seal_inline(&st, 2, &["fin"]).await;
        let tok = evidence_token(5, &["fin"]);
        for _ in 0..3 {
            let body = body_json(
                crate::rest::router(st.clone())
                    .oneshot(get(&format!("/v1/evidence/{id}/rows"), &tok))
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(body["rows"][0]["amount"], "2770001.00");
        }
    }

    // -----------------------------------------------------------------------
    // The resolution audit
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn resolutions_are_audited_including_the_denials() {
        let st = state().await;
        let id = seal_inline(&st, 7, &["fin"]).await;

        // One allowed read and one refused one.
        crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id}"),
                &evidence_token(9, &["fin"]),
            ))
            .await
            .unwrap();
        crate::rest::router(st.clone())
            .oneshot(get(
                &format!("/v1/evidence/{id}/rows"),
                &evidence_token(3, &["fin"]),
            ))
            .await
            .unwrap();

        let body = body_json(
            crate::rest::router(st)
                .oneshot(
                    axum::http::Request::get(format!("/v1/evidence/{id}/accesses"))
                        .header("authorization", "Bearer mgmt-token")
                        .header("x-munarium-uid", "operator")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let rows = body["accesses"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            2,
            "both the read AND the denial are audited: {body}"
        );
        // Newest first: the denial happened second.
        assert_eq!(rows[0]["outcome"], "denied");
        assert_eq!(rows[0]["kind"], "rows");
        assert_eq!(rows[1]["outcome"], "ok");
        assert_eq!(rows[1]["kind"], "manifest");
        // And nothing about the DATA is in the audit trail.
        let text = serde_json::to_string(&body).unwrap();
        assert!(
            !text.contains("2770001"),
            "the audit must not hold rows: {text}"
        );
        assert!(
            !text.contains("EMEA"),
            "the audit must not hold rows: {text}"
        );
    }

    #[tokio::test]
    async fn the_audit_is_mgmt_only() {
        // A service that can seal evidence has no business enumerating who
        // read it.
        let st = state().await;
        let id = seal_inline(&st, 2, &["fin"]).await;
        let resp = crate::rest::router(st)
            .oneshot(get(
                &format!("/v1/evidence/{id}/accesses"),
                &evidence_token(9, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
    }

    // -----------------------------------------------------------------------
    // Retention
    // -----------------------------------------------------------------------
    //
    // The package-1 note here said the `evidence-expired` path had code and no
    // test, because nothing could reach the `Purged` state without a back door
    // into the state machine. The janitor and the purge route are that door,
    // opened properly, so the tests below are the ones that note deferred.

    /// A manifest with an explicit retention block.
    fn manifest_with_retention(
        level: i32,
        compartments: &[&str],
        expires_at: Option<&str>,
        legal_hold: bool,
    ) -> serde_json::Value {
        let mut m = manifest(level, compartments);
        m["retention"] = serde_json::json!({
            "expires_at": expires_at,
            "legal_hold": legal_hold,
        });
        m
    }

    fn mgmt(path: &str, method: &str) -> axum::http::request::Builder {
        axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", "Bearer mgmt-token")
            .header("x-munarium-uid", "operator")
    }

    async fn seal_with_retention(
        st: &Arc<AppState>,
        expires_at: Option<&str>,
        legal_hold: bool,
    ) -> String {
        let body = body_json(
            crate::rest::router(st.clone())
                .oneshot(post_seal(
                    &evidence_token(9, &["fin", "hr"]),
                    seal_body(
                        manifest_with_retention(2, &["fin"], expires_at, legal_hold),
                        Some(CSV.as_bytes()),
                    ),
                ))
                .await
                .unwrap(),
        )
        .await;
        body["evidence_id"]
            .as_str()
            .unwrap_or_else(|| panic!("seal failed: {body}"))
            .to_string()
    }

    #[tokio::test]
    async fn a_purged_artifact_resolves_expired_not_missing() {
        // The whole reason the metadata row survives a purge. A citation to
        // expired evidence must read as an honest statement about a retention
        // policy, never as though the citation had been fabricated.
        let st = state().await;
        let id = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), false).await;
        let tok = evidence_token(5, &["fin"]);

        // Before: it resolves.
        let resp = crate::rest::router(st.clone())
            .oneshot(get(&format!("/v1/evidence/{id}"), &tok))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);

        let purged = crate::evidence_api::purge_once(&st, 100)
            .await
            .expect("sweep");
        assert_eq!(purged, 1, "the expired artifact must be swept");

        // After: 410 with the expired slug, NOT 404.
        let resp = crate::rest::router(st.clone())
            .oneshot(get(&format!("/v1/evidence/{id}"), &tok))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::GONE);
        let body = body_json(resp).await;
        assert!(
            body["type"].as_str().unwrap().contains("evidence-expired"),
            "{body}"
        );

        // And the rows are gone too, by the same slug.
        let resp = crate::rest::router(st)
            .oneshot(get(&format!("/v1/evidence/{id}/rows"), &tok))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::GONE);
    }

    #[tokio::test]
    async fn an_unexpired_artifact_is_not_swept() {
        let st = state().await;
        let id = seal_with_retention(&st, Some("2099-01-01T00:00:00Z"), false).await;
        assert_eq!(
            crate::evidence_api::purge_once(&st, 100)
                .await
                .expect("sweep"),
            0
        );
        let resp = crate::rest::router(st)
            .oneshot(get(
                &format!("/v1/evidence/{id}"),
                &evidence_token(5, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn an_artifact_with_no_retention_block_is_never_swept() {
        // An artifact nobody gave a lifetime to is KEPT, not guessed at. A
        // janitor that invented a default retention would delete regulated
        // data on a schedule nobody chose.
        let st = state().await;
        let id = seal_inline(&st, 2, &["fin"]).await; // no retention block at all
        assert_eq!(
            crate::evidence_api::purge_once(&st, 100)
                .await
                .expect("sweep"),
            0
        );
        let resp = crate::rest::router(st)
            .oneshot(get(
                &format!("/v1/evidence/{id}"),
                &evidence_token(5, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn a_legal_hold_survives_expiry() {
        // The point of a hold: expired AND held means kept, indefinitely.
        let st = state().await;
        let id = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), true).await;
        assert_eq!(
            crate::evidence_api::purge_once(&st, 100)
                .await
                .expect("sweep"),
            0,
            "an artifact on legal hold must survive its own expiry"
        );
        let resp = crate::rest::router(st)
            .oneshot(get(
                &format!("/v1/evidence/{id}"),
                &evidence_token(5, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn a_hold_blocks_deletion_but_never_reading() {
        let st = state().await;
        let id = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), true).await;

        // Delete is refused, with the slug that makes a hold mean something.
        let resp = crate::rest::router(st.clone())
            .oneshot(
                mgmt(&format!("/v1/evidence/{id}"), "DELETE")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
        let body = body_json(resp).await;
        assert!(
            body["type"].as_str().unwrap().contains("evidence-on-hold"),
            "{body}"
        );

        // Reading is untouched — a hold preserves evidence, it does not hide it.
        let resp = crate::rest::router(st)
            .oneshot(get(
                &format!("/v1/evidence/{id}"),
                &evidence_token(5, &["fin"]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn lifting_a_hold_lets_the_janitor_take_it() {
        let st = state().await;
        let id = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), true).await;
        assert_eq!(
            crate::evidence_api::purge_once(&st, 100)
                .await
                .expect("sweep"),
            0
        );

        let resp = crate::rest::router(st.clone())
            .oneshot(
                mgmt(&format!("/v1/evidence/{id}/legal-hold"), "POST")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"hold":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NO_CONTENT);

        assert_eq!(
            crate::evidence_api::purge_once(&st, 100)
                .await
                .expect("sweep"),
            1,
            "with the hold lifted the expired artifact is due"
        );
    }

    #[tokio::test]
    async fn a_hold_can_be_placed_after_the_fact() {
        let st = state().await;
        let id = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), false).await;
        let resp = crate::rest::router(st.clone())
            .oneshot(
                mgmt(&format!("/v1/evidence/{id}/legal-hold"), "POST")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"hold":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NO_CONTENT);
        assert_eq!(
            crate::evidence_api::purge_once(&st, 100)
                .await
                .expect("sweep"),
            0,
            "a hold placed after sealing must still stop the janitor"
        );
        // And the read reflects it — the column is overlaid onto the manifest.
        let body = body_json(
            crate::rest::router(st)
                .oneshot(get(
                    &format!("/v1/evidence/{id}"),
                    &evidence_token(5, &["fin"]),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(body["retention"]["legal_hold"], true, "{body}");
    }

    #[tokio::test]
    async fn purge_and_hold_are_mgmt_only() {
        // A service that can SEAL evidence must not be able to destroy it, nor
        // to lift a hold somebody placed on it.
        let st = state().await;
        let id = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), false).await;
        let tok = evidence_token(9, &["fin", "hr"]);

        let resp = crate::rest::router(st.clone())
            .oneshot(
                axum::http::Request::delete(format!("/v1/evidence/{id}"))
                    .header("authorization", format!("Bearer {tok}"))
                    .header("x-munarium-uid", "matrix")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);

        let resp = crate::rest::router(st)
            .oneshot(
                axum::http::Request::post(format!("/v1/evidence/{id}/legal-hold"))
                    .header("authorization", format!("Bearer {tok}"))
                    .header("x-munarium-uid", "matrix")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"hold":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_replayed_purge_reports_it_rather_than_re_running() {
        let st = state().await;
        let id = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), false).await;

        let first = body_json(
            crate::rest::router(st.clone())
                .oneshot(
                    mgmt(&format!("/v1/evidence/{id}"), "DELETE")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(first["purged"], true);

        let second = body_json(
            crate::rest::router(st)
                .oneshot(
                    mgmt(&format!("/v1/evidence/{id}"), "DELETE")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(second["purged"], false, "a replayed purge must be visible");
    }

    #[tokio::test]
    async fn a_replayed_purge_removes_bytes_that_came_back() {
        let st = state().await;
        let id = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), false).await;
        let tenant = "tenant-default";
        let path = format!("evidence/{id}");
        let key = munarium_core::sources::SourceKey::new(tenant, &path, "").unwrap();
        assert!(crate::evidence_api::op_purge(&st, tenant, &id)
            .await
            .unwrap());
        st.source_store()
            .put(&key, "text/csv", CSV.as_bytes())
            .await
            .unwrap();

        assert!(!crate::evidence_api::op_purge(&st, tenant, &id)
            .await
            .unwrap());
        let gone = st.source_store().get(&key).await;
        assert!(matches!(
            gone,
            Err(munarium_core::KernelError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn a_second_sweep_purges_nothing_twice() {
        // N-replica safety, in the small: the mark is conditional, so a second
        // sweep over the same artifact claims nothing.
        let st = state().await;
        let _ = seal_with_retention(&st, Some("2020-01-01T00:00:00Z"), false).await;
        assert_eq!(
            crate::evidence_api::purge_once(&st, 100)
                .await
                .expect("sweep"),
            1
        );
        assert_eq!(
            crate::evidence_api::purge_once(&st, 100)
                .await
                .expect("sweep"),
            0
        );
    }

    // -----------------------------------------------------------------------
    // The reserved keyspace
    // -----------------------------------------------------------------------
    //
    // There is no HTTP test here, and the reason is worth recording rather
    // than papering over. `PUT /v1/sources` requires the Postgres store, so
    // over a memory-backed router it refuses with "retrieval requires the
    // postgres store" — the same 400 the reserved-prefix rule would produce,
    // for an entirely different reason. A test asserting 400 would have
    // passed whether or not the guard existed, which is worse than no test.
    //
    // The rule is a pure predicate, so it is tested where it can actually be
    // exercised: `munarium_core::sources::refuse_reserved_document_path`, in
    // that module's own tests (prefix vs substring, nested paths, and the
    // paths that merely mention "evidence" and must still be accepted). The
    // one-line call site in `munarium-retrieval-pg::put_source` is covered by
    // the Postgres tier.
}
