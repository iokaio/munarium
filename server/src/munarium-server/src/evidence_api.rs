// SPDX-License-Identifier: Apache-2.0
//! The sealed evidence plane — seal, commit, resolve.
//!
//! An evidence artifact is the exact typed result an answer was computed from.
//! Munarium Matrix produces them; this module is where they become durable,
//! access-checked and replayable. The server owns the plane deliberately:
//! Matrix never writes a server table, so "seal" is a public, idempotent,
//! authorized API call and not a database reach-around.
//!
//! # The five decisions worth knowing
//!
//! **Both hashes are verified before anything is stored.** `artifact_hash`
//! must match the bytes received, and the bytes must be the length the
//! manifest declared. Verifying only the byte hash would let a re-serialized
//! result masquerade as a new one; not verifying it would let corruption
//! through. On mismatch nothing is written — an artifact whose bytes are not
//! the bytes it claims is worse than no artifact.
//!
//! **Two idempotency layers, named.** The request layer is the usual
//! `Idempotency-Key` header. The domain layer is
//! `(tenant, logical_result_hash, policy_version, authorization_class)` —
//! sealing the same logical result under the same policy and clearance is the
//! same seal, whatever the caller sends. The domain layer is what makes a
//! retrying Matrix replica safe; the header layer is what makes a retrying
//! HTTP client safe. They are different problems.
//!
//! **Authorization is per artifact, not per route.** The `evidence` scope says
//! "this principal participates in the evidence plane"; the artifact's
//! authorization class says "and only within this clearance". A resolving
//! session must *dominate* the class — at least the level, and every
//! compartment — and an under-cleared caller gets the same answer whether or
//! not the artifact exists, because "this exists and is above you" is itself a
//! disclosure.
//!
//! **The audit records that a read happened, never what was read.** An audit
//! table holding the regulated data it audits is a second copy of the problem.
//!
//! **Sealing is a data-plane write, so the uid rules apply.** Every call
//! carries `X-Munarium-Uid` like every other `/v1` request, and that uid is
//! what lands in the access log.

use std::sync::Arc;

use base64::Engine;
use munarium_core::evidence::{
    EvidenceAccess, EvidenceArtifact, EvidenceGrant, EvidenceManifest, EvidenceState, SealOutcome,
    DEFAULT_ROW_LIMIT, EVIDENCE_PATH_PREFIX, GRANT_TTL_SECS, INLINE_SEAL_MAX_BYTES,
    MAX_ARTIFACT_BYTES, MEDIA_TYPE_CSV,
};
use munarium_core::sources::{
    SourceDigest, SourceKey, SourceWriteError, VerifiedWrite, SOURCE_WINDOW,
};
use munarium_core::KernelError;

use crate::error::{ApiError, CustomError};

/// Local alias, matching every other api module in this crate.
pub type ApiResult<T> = std::result::Result<T, ApiError>;
use crate::state::AppState;

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// The blob path for an artifact's bytes, inside the reserved keyspace.
///
/// The `evidence/` prefix is refused on every document ingress path, so a
/// document can never collide with an artifact. Note that authorization is
/// NEVER inferred from this path — it comes from the artifact row — which is
/// why the path can be this boring.
fn blob_path(evidence_id: &str) -> String {
    format!("{EVIDENCE_PATH_PREFIX}{evidence_id}")
}

fn new_evidence_id() -> String {
    format!("ev-{}", uuid::Uuid::new_v4().simple())
}

/// Parse and validate the manifest, and check the caller may seal at the class
/// it declares.
///
/// That last check is the one worth explaining. A principal may not seal an
/// artifact into a class it could not itself read: otherwise a low-clearance
/// service could mint high-clearance evidence, and every later reader would
/// trust a class nobody was ever authorized to assert. Sealing UP is the
/// forgery; sealing down is merely conservative.
fn parse_manifest(
    raw: &serde_json::Value,
    access: &munarium_access::AccessCtx,
) -> ApiResult<EvidenceManifest> {
    let mut manifest: EvidenceManifest = serde_json::from_value(raw.clone()).map_err(|e| {
        ApiError::Mesh(KernelError::InvalidInput(format!(
            "manifest is invalid: {e}"
        )))
    })?;
    manifest.validate().map_err(ApiError::Mesh)?;

    if manifest.tenant != access.tenant_id {
        return Err(ApiError::Mesh(KernelError::InvalidInput(format!(
            "manifest declares tenant '{}' but the token is scoped to '{}'",
            manifest.tenant, access.tenant_id
        ))));
    }
    if !manifest.authorization_class.dominated_by(
        access.level,
        &access.compartments,
        access.all_compartments,
    ) {
        return Err(ApiError::Custom(CustomError::evidence_forbidden()));
    }
    // The id is the server's to assign; a caller-supplied one is ignored
    // rather than honored, so a client cannot choose an id to collide with.
    manifest.evidence_id = None;
    Ok(manifest)
}

fn length_mismatch(manifest: &EvidenceManifest, actual: u64) -> ApiError {
    ApiError::Custom(CustomError::evidence_hash_mismatch(format!(
        "manifest declares bytes_len {} but {actual} bytes arrived",
        manifest.bytes_len
    )))
}

fn hash_mismatch(manifest: &EvidenceManifest, actual: &str) -> ApiError {
    ApiError::Custom(CustomError::evidence_hash_mismatch(format!(
        "artifact_hash mismatch: manifest declares {}, the bytes hash to sha256:{actual}",
        manifest.artifact_hash
    )))
}

/// Verify the bytes are the bytes the manifest declared. Fails closed.
pub(crate) fn verify_bytes(manifest: &EvidenceManifest, bytes: &[u8]) -> ApiResult<()> {
    use sha2::Digest;
    if bytes.len() as i64 != manifest.bytes_len {
        return Err(length_mismatch(manifest, bytes.len() as u64));
    }
    let digest = hex::encode(sha2::Sha256::digest(bytes));
    if manifest.artifact_hash.strip_prefix("sha256:") != Some(&digest) {
        return Err(hash_mismatch(manifest, &digest));
    }
    Ok(())
}

/// Keep publication separate so a rejected body never spends a grant.
async fn stage_bytes<'a>(
    state: &'a AppState,
    manifest: &'a EvidenceManifest,
    key: &'a SourceKey,
    upload: Upload,
    limit: usize,
) -> ApiResult<Box<dyn VerifiedWrite + 'a>> {
    let actual = upload.len() as u64;
    let refusal = |error| match error {
        SourceWriteError::Length(_) => length_mismatch(manifest, actual),
        SourceWriteError::Digest(digest) => hash_mismatch(manifest, &digest),
        SourceWriteError::Store(error) => ApiError::Mesh(error),
    };
    munarium_store_pg::original_writers::before_io(
        state.pg_pool(),
        key,
        state.source_store().store_identity(),
    )
    .await?;
    let mut stage = state
        .source_store()
        .begin_write(
            key,
            &manifest.media_type,
            manifest.bytes_len as usize,
            limit,
        )
        .await
        .map_err(refusal)?;
    upload.write_to(stage.as_mut()).await.map_err(refusal)?;
    stage.verify().map_err(refusal)
}

/// `POST /v1/evidence` — inline seal, or issue an upload grant.
pub async fn op_seal(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    raw_manifest: &serde_json::Value,
    bytes_base64: Option<&str>,
) -> ApiResult<munarium_api_types::SealEvidenceResponse> {
    munarium_store_pg::original_writers::run(
        state.pg_pool(),
        seal_admitted(state, access, raw_manifest, bytes_base64),
    )
    .await
}

async fn seal_admitted(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    raw_manifest: &serde_json::Value,
    bytes_base64: Option<&str>,
) -> ApiResult<munarium_api_types::SealEvidenceResponse> {
    let manifest = parse_manifest(raw_manifest, access)?;
    let tenant = manifest.tenant.clone();
    let evidence = state.evidence();

    // The domain idempotency layer, checked BEFORE any bytes are written. A
    // retrying replica must not re-upload a hundred megabytes to discover the
    // seal already happened.
    let domain_key = manifest.domain_key();
    if let Some(existing) = evidence.find_by_domain_key(&tenant, &domain_key).await? {
        return Ok(munarium_api_types::SealEvidenceResponse {
            evidence_id: existing.evidence_id,
            state: existing.state.as_str().to_string(),
            created: false,
            grant: None,
        });
    }

    let evidence_id = new_evidence_id();
    let path = blob_path(&evidence_id);

    match bytes_base64 {
        // ---- inline: verify, store, register committed, all in one call ----
        Some(b64) => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| {
                    ApiError::Mesh(KernelError::InvalidInput(format!(
                        "bytes_base64 is not valid base64: {e}"
                    )))
                })?;
            if bytes.len() > INLINE_SEAL_MAX_BYTES {
                return Err(ApiError::Custom(CustomError::evidence_too_large(
                    bytes.len(),
                    INLINE_SEAL_MAX_BYTES,
                )));
            }
            let key = SourceKey::new(&tenant, &path, trim_hash(&manifest.artifact_hash))
                .map_err(ApiError::Mesh)?;
            let len = bytes.len();
            let upload = Upload::Memory(bytes.into());
            let ready = stage_bytes(state, &manifest, &key, upload, INLINE_SEAL_MAX_BYTES).await?;

            let now = now_rfc3339();
            let artifact = EvidenceArtifact {
                evidence_id: evidence_id.clone(),
                tenant: tenant.clone(),
                state: EvidenceState::Committed,
                manifest: manifest.clone(),
                blob_path: path.clone(),
                created_at: now.clone(),
                committed_at: Some(now),
            };
            // Bytes first, metadata second. The other order can leave a
            // committed row pointing at bytes that were never written — a
            // citation that resolves to nothing. This order can leave an
            // orphan blob, which costs storage and lies to nobody.
            if let Some(pool) = state.pg_pool() {
                munarium_store_pg::quota::renew(pool, &tenant, len).await?;
            }
            munarium_store_pg::original_writers::before_io(
                state.pg_pool(),
                &key,
                state.source_store().store_identity(),
            )
            .await?;
            ready.finish().await?;

            let SealOutcome {
                evidence_id,
                created,
                ..
            } = evidence.register(&artifact, None).await?;
            // The state is THIS artifact's, not a constant: losing the
            // domain-key race to a concurrent GRANT-flow seal hands back the
            // winner's id, and that artifact is `pending` until its bytes
            // are committed. Reporting `committed` for it would send a
            // caller to cite evidence that does not resolve yet.
            let state = if created {
                EvidenceState::Committed
            } else {
                evidence
                    .get(&tenant, &evidence_id)
                    .await?
                    .map(|a| a.state)
                    .unwrap_or(EvidenceState::Committed)
            };
            Ok(munarium_api_types::SealEvidenceResponse {
                evidence_id,
                state: state.as_str().to_string(),
                created,
                grant: None,
            })
        }
        // ---- grant: register pending, hand back a single-use capability ----
        None => {
            let now = chrono::Utc::now();
            let artifact = EvidenceArtifact {
                evidence_id: evidence_id.clone(),
                tenant: tenant.clone(),
                state: EvidenceState::Pending,
                manifest,
                blob_path: path,
                created_at: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                committed_at: None,
            };
            let grant = EvidenceGrant {
                grant_id: format!("gr-{}", uuid::Uuid::new_v4().simple()),
                evidence_id: evidence_id.clone(),
                tenant: tenant.clone(),
                expires_at: (now + chrono::Duration::seconds(GRANT_TTL_SECS))
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                used_at: None,
            };
            let outcome = evidence.register(&artifact, Some(&grant)).await?;
            Ok(munarium_api_types::SealEvidenceResponse {
                evidence_id: outcome.evidence_id,
                state: EvidenceState::Pending.as_str().to_string(),
                created: outcome.created,
                grant: outcome.grant.map(|g| munarium_api_types::EvidenceGrantDto {
                    grant_id: g.grant_id,
                    expires_at: g.expires_at,
                }),
            })
        }
    }
}

/// The object store keys blobs by content hash; the manifest carries the
/// `sha256:` prefix and `SourceKey` wants the bare digest.
fn trim_hash(hash: &str) -> &str {
    hash.strip_prefix("sha256:").unwrap_or(hash)
}

pub(crate) mod upload;
use upload::Upload;

/// Check the upload credential before accepting bytes. A slow sender can
/// outlive or race a grant, so op_put_bytes still verifies and spends it.
pub(crate) async fn preflight_upload(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    id: &str,
    grant: &str,
) -> ApiResult<EvidenceManifest> {
    let store = state.evidence();
    if !store
        .grant_available(&access.tenant_id, id, grant, &now_rfc3339())
        .await?
    {
        return Err(CustomError::evidence_grant_invalid().into());
    }
    let artifact = store
        .get(&access.tenant_id, id)
        .await?
        .ok_or_else(CustomError::evidence_grant_invalid)?;
    if !artifact.manifest.authorization_class.dominated_by(
        access.level,
        &access.compartments,
        access.all_compartments,
    ) {
        return Err(CustomError::evidence_forbidden().into());
    }
    Ok(artifact.manifest)
}

/// `PUT /v1/evidence/{id}/bytes` — spend a grant and store the bytes.
pub(crate) async fn op_put_bytes(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
    grant_id: &str,
    upload: impl Into<Upload>,
) -> ApiResult<()> {
    munarium_store_pg::original_writers::run(
        state.pg_pool(),
        put_admitted(state, access, evidence_id, grant_id, upload.into()),
    )
    .await
}

async fn put_admitted(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
    grant_id: &str,
    upload: Upload,
) -> ApiResult<()> {
    let tenant = &access.tenant_id;
    let evidence = state.evidence();
    let Some(artifact) = evidence.get(tenant, evidence_id).await? else {
        // Same answer as an invalid grant. A caller without a valid grant
        // learns nothing about which ids exist.
        return Err(ApiError::Custom(CustomError::evidence_grant_invalid()));
    };
    if !artifact.manifest.authorization_class.dominated_by(
        access.level,
        &access.compartments,
        access.all_compartments,
    ) {
        return Err(ApiError::Custom(CustomError::evidence_forbidden()));
    }

    // Verify BEFORE spending the grant. A caller who uploads corrupt bytes
    // should be able to retry; burning their single-use grant on a hash
    // mismatch would turn a client-side error into an unrecoverable one.
    let key = SourceKey::new(
        tenant,
        &artifact.blob_path,
        trim_hash(&artifact.manifest.artifact_hash),
    )
    .map_err(ApiError::Mesh)?;
    // A store that got pieces makes no copy of the whole artifact.
    let copy = match &upload {
        Upload::Memory(bytes) => bytes.len(),
        Upload::File(_) => 0,
    };
    let ready = stage_bytes(state, &artifact.manifest, &key, upload, MAX_ARTIFACT_BYTES).await?;

    // A refusal to allocate the storage copy must not spend a grant.
    let _store = state.memory.reserve(copy)?;
    let spent = evidence
        .consume_grant(tenant, evidence_id, grant_id, &now_rfc3339())
        .await?;
    if spent.is_none() {
        return Err(ApiError::Custom(CustomError::evidence_grant_invalid()));
    }

    let ticket = munarium_store_pg::quota::current();
    munarium_store_pg::original_writers::before_io(
        state.pg_pool(),
        &key,
        state.source_store().store_identity(),
    )
    .await?;
    ready.finish().await?;
    if let Some(ticket) = ticket {
        state
            .quotas
            .finish_grant(
                tenant,
                evidence_id,
                &artifact.manifest.artifact_hash,
                artifact.manifest.bytes_len,
                ticket,
            )
            .await?;
    }
    Ok(())
}

/// `POST /v1/evidence/{id}/commit` — the grant flow's final step.
pub async fn op_commit(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
) -> ApiResult<munarium_api_types::CommitEvidenceResponse> {
    munarium_store_pg::original_writers::run(
        state.pg_pool(),
        commit_admitted(state, access, evidence_id),
    )
    .await
}

async fn commit_admitted(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
) -> ApiResult<munarium_api_types::CommitEvidenceResponse> {
    let tenant = &access.tenant_id;
    let evidence = state.evidence();
    let Some(artifact) = evidence.get(tenant, evidence_id).await? else {
        return Err(ApiError::Mesh(KernelError::NotFound {
            kind: "evidence",
            id: evidence_id.to_string(),
        }));
    };
    if !artifact.manifest.authorization_class.dominated_by(
        access.level,
        &access.compartments,
        access.all_compartments,
    ) {
        return Err(ApiError::Custom(CustomError::evidence_forbidden()));
    }

    // Re-read the stored bytes and verify both declared facts again. This is
    // the atomic step the plan asks for: commit is the moment the artifact
    // becomes citable, so it is the moment the claim "these bytes are that
    // hash" must be true — not the moment the upload happened to succeed.
    let key = SourceKey::new(
        tenant,
        &artifact.blob_path,
        trim_hash(&artifact.manifest.artifact_hash),
    )
    .map_err(ApiError::Mesh)?;
    let manifest = &artifact.manifest;
    let window = state.memory.reserve_exact(SOURCE_WINDOW)?;
    let digest = state
        .source_store()
        .digest(&key)
        .await
        .map_err(|e| match e {
            // Only an absent upload asks the client to upload again.
            KernelError::NotFound { .. } => {
                ApiError::Custom(CustomError::evidence_not_committed(evidence_id))
            }
            other => ApiError::Mesh(other),
        })?;
    drop(window);
    match digest {
        SourceDigest::Incomplete(len) => return Err(length_mismatch(manifest, len)),
        SourceDigest::Complete { bytes_len, sha256 } => {
            if bytes_len != manifest.bytes_len as u64 {
                return Err(length_mismatch(manifest, bytes_len));
            }
            if manifest.artifact_hash.strip_prefix("sha256:") != Some(&sha256) {
                return Err(hash_mismatch(manifest, &sha256));
            }
        }
    }

    let committed = evidence.commit(tenant, evidence_id, &now_rfc3339()).await?;
    Ok(munarium_api_types::CommitEvidenceResponse {
        evidence_id: evidence_id.to_string(),
        state: EvidenceState::Committed.as_str().to_string(),
        committed,
    })
}

/// Authorize one read. A refusal is recorded here. The caller records the
/// successful access, because that is an effect, and only after the read has
/// been admitted.
async fn authorize_read(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    audit: &mut EvidenceAccess,
) -> ApiResult<EvidenceArtifact> {
    let evidence = state.evidence();
    let found = evidence.get(&audit.tenant, &audit.evidence_id).await?;
    let Some(artifact) = found else {
        // Deliberately NOT audited: there is no artifact to attach the row to,
        // and recording every miss would let an unauthenticated scan fill the
        // table. A 404 here is also the honest answer — the id does not exist
        // in this tenant.
        return Err(ApiError::Mesh(KernelError::NotFound {
            kind: "evidence",
            id: audit.evidence_id.clone(),
        }));
    };
    if let Err(error) = readable(&artifact, access) {
        if matches!(&error, ApiError::Custom(e) if e.slug == "evidence-expired") {
            audit.outcome = "expired".into();
        }
        if let Err(failed) = evidence.record_access(audit).await {
            tracing::error!(evidence_id = %audit.evidence_id, error = %failed, "a refused evidence read could not be recorded");
        }
        return Err(error);
    }
    if let Some(pool) = state.pg_pool() {
        if let Some(reason) = munarium_store_pg::original_restore::unavailable(
            pool,
            &audit.tenant,
            "evidence",
            &audit.evidence_id,
        )
        .await?
        {
            audit.outcome = "expired".into();
            evidence.record_access(audit).await?;
            let mut error = CustomError::evidence_expired(&audit.evidence_id);
            error.detail = if reason == "lost" {
                "The operator reported this evidence lost during recovery."
            } else {
                "This evidence was erased after the recovery point."
            }
            .into();
            return Err(ApiError::Custom(error));
        }
    }
    audit.outcome = "ok".into();
    Ok(artifact)
}

fn access_record(
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
    kind: &str,
    rows: Option<(i64, i64)>,
    mcp_invocation_id: Option<&str>,
) -> EvidenceAccess {
    EvidenceAccess {
        evidence_id: evidence_id.to_string(),
        tenant: access.tenant_id.clone(),
        uid: access.uid.clone(),
        kind: kind.to_string(),
        row_from: rows.map(|r| r.0),
        row_limit: rows.map(|r| r.1),
        outcome: "denied".into(),
        at: now_rfc3339(),
        mcp_invocation_id: mcp_invocation_id.map(str::to_string),
    }
}

/// Resolve an artifact for reading: exists, dominated, committed, not purged.
///
/// One helper for both read routes so the four checks cannot drift between
/// them — and so the audit row is written on the denial paths too, which is
/// where an audit log actually earns its keep.
pub(crate) async fn resolve_readable(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
    kind: &str,
    mcp_invocation_id: Option<&str>,
) -> ApiResult<EvidenceArtifact> {
    let mut audit = access_record(access, evidence_id, kind, None, mcp_invocation_id);
    let artifact = authorize_read(state, access, &mut audit).await?;
    state.evidence().record_access(&audit).await?;
    Ok(artifact)
}

/// Shared by the audited read and the locked release check.
pub(crate) fn readable(
    artifact: &EvidenceArtifact,
    access: &munarium_access::AccessCtx,
) -> ApiResult<()> {
    let evidence_id = &artifact.evidence_id;
    if !artifact.manifest.authorization_class.dominated_by(
        access.level,
        &access.compartments,
        access.all_compartments,
    ) {
        return Err(ApiError::Custom(CustomError::evidence_forbidden()));
    }
    if artifact.state == EvidenceState::Purged {
        return Err(ApiError::Custom(CustomError::evidence_expired(evidence_id)));
    }
    if artifact.state != EvidenceState::Committed {
        return Err(ApiError::Custom(CustomError::evidence_not_committed(
            evidence_id,
        )));
    }
    Ok(())
}

/// `GET /v1/evidence/{id}` — the manifest, access-checked and audited.
///
/// Returns the manifest UNWRAPPED, because that is what the contract says the
/// route returns. An earlier draft wrapped it in `{evidence_id, state,
/// manifest}`; the Matrix client — written against the contract — could not
/// read that, and the live tier is what caught it. The wrapper added nothing:
/// `evidence_id` is stamped onto the manifest here, and `state` could only
/// ever be `committed` (pending answers 409, purged answers 410), so a 200
/// already carries that information.
pub async fn op_get_manifest(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
    mcp_invocation_id: Option<&str>,
) -> ApiResult<munarium_api_types::EvidenceManifestResponse> {
    let artifact =
        resolve_readable(state, access, evidence_id, "manifest", mcp_invocation_id).await?;
    let mut manifest = artifact.manifest;
    manifest.evidence_id = Some(artifact.evidence_id.clone());
    serde_json::to_value(&manifest).map_err(|e| ApiError::Mesh(KernelError::Storage(e.to_string())))
}

/// `GET /v1/evidence/{id}/rows` — a bounded, audited window over the bytes.
///
/// Only the canonical CSV form is decoded here. Parquet is sealed and replayed
/// byte-for-byte but not parsed by the server: pulling a Parquet reader into
/// the image to paginate rows would be a large dependency for a convenience,
/// and the guarantee that matters (G1, replay) is about the bytes, which are
/// intact either way. A caller wanting Parquet rows reads the artifact.
pub async fn op_get_rows(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
    from: usize,
    limit: usize,
    mcp_invocation_id: Option<&str>,
) -> ApiResult<(
    munarium_api_types::EvidenceRowsResponse,
    crate::body_budget::Room,
)> {
    let limit =
        crate::limit_notice::adjust(munarium_limits::Limit::EvidenceRows, limit as i128) as usize;
    let row_from = i64::try_from(from)
        .map_err(|_| KernelError::InvalidInput("row from exceeds signed-64 range".into()))?;
    let row_limit = i64::try_from(limit)
        .map_err(|_| KernelError::InvalidInput("row limit exceeds signed-64 range".into()))?;
    let rows = Some((row_from, row_limit));
    let mut audit = access_record(access, evidence_id, "rows", rows, mcp_invocation_id);
    let artifact = authorize_read(state, access, &mut audit).await?;
    let columns: Vec<&str> = artifact
        .manifest
        .schema
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    let servable = if artifact.manifest.media_type == MEDIA_TYPE_CSV {
        validate_unique_column_names(&columns)
    } else {
        Err(ApiError::Mesh(KernelError::InvalidInput(format!(
            "rows are served for '{MEDIA_TYPE_CSV}' artifacts only; this artifact is '{}'. \
             Its bytes are sealed and replayable, but this server does not decode them",
            artifact.manifest.media_type
        ))))
    };
    // A full memory pool refuses before the successful access is recorded, and
    // the read starts after it. An MCP read already has a durable invocation.
    let admitted = mcp_invocation_id.is_some();
    let (tables, memory) = (&state.evidence_tables, &state.memory);
    // The MCP layer holds memory for its result, which is made after the page.
    let covered = if admitted {
        state.mcp.settings.reserved()
    } else {
        0
    };
    let page_room = |table: &crate::evidence_tables::EvidenceTable| {
        let most = table.page_bytes(from, limit, &columns);
        memory.room(most.saturating_sub(covered), crate::body_budget::FEWER_ROWS)
    };
    let found = match servable {
        Ok(()) => {
            let key = SourceKey::new(
                &access.tenant_id,
                &artifact.blob_path,
                trim_hash(&artifact.manifest.artifact_hash),
            )
            .map_err(ApiError::Mesh)?;
            let room = tables.room(memory, &key, &artifact.manifest, admitted)?;
            let page = tables.present(&key).map(|t| page_room(&t)).transpose()?;
            Ok((key, room, page))
        }
        Err(refusal) => Err(refusal),
    };
    state.evidence().record_access(&audit).await?;
    let (key, room, page_memory) = found?;
    let (store, manifest) = (state.source_store(), &artifact.manifest);
    let read = tables.enter(store, memory, key, manifest, admitted, room)?;
    let table = read.table().await?;
    // The size of this page is known only now if the table was not at hand.
    // The access is then recorded already, and a full pool still refuses.
    let page_memory = match page_memory {
        Some(room) => room,
        None => page_room(&table)?,
    };
    let page = table
        .page(from, limit, &columns)
        .map_err(|detail| ApiError::Custom(CustomError::evidence_malformed(detail)))?;

    Ok((
        munarium_api_types::EvidenceRowsResponse {
            evidence_id: artifact.evidence_id,
            from,
            has_more: from + page.len() < table.total(),
            rows: page,
            total: Some(table.total()),
        },
        page_memory,
    ))
}

fn validate_unique_column_names(columns: &[&str]) -> ApiResult<()> {
    let mut seen = std::collections::HashSet::with_capacity(columns.len());
    for name in columns {
        if !seen.insert(*name) {
            return Err(ApiError::Custom(CustomError::evidence_malformed(format!(
                "manifest schema contains duplicate column name '{name}'"
            ))));
        }
    }
    Ok(())
}

/// Default row window when the caller does not ask.
pub fn default_row_limit() -> usize {
    DEFAULT_ROW_LIMIT
}

/// Recent resolutions of an artifact — operator-facing, mgmt-gated at the
/// route. Returns *that* reads happened, never what was read.
pub async fn op_accesses(
    state: &AppState,
    tenant: &str,
    evidence_id: &str,
    limit: usize,
) -> ApiResult<Vec<EvidenceAccess>> {
    Ok(state
        .evidence()
        .accesses(tenant, evidence_id, limit)
        .await?)
}

/// One retention sweep: delete the bytes of every expired, unheld artifact,
/// then mark each purged.
///
/// Returns how many were purged. Safe to run on N instances at once — the byte
/// delete is idempotent and the mark is conditional, so a duplicated sweep is
/// wasted effort rather than a correctness problem, and no advisory lock is
/// needed.
///
/// **The order is deliberate: bytes first, then the row.** Delete-then-mark can
/// leave a row still reading `committed` while its bytes are gone — untidy for
/// one interval, but self-healing, because the next sweep still sees the row as
/// due and finishes the job. Mark-then-delete would instead leave an artifact
/// reporting itself purged while its regulated bytes sat on disk, and no later
/// sweep would revisit it. A retention system may be briefly untidy; it may not
/// quietly fail to delete.
pub async fn purge_once(state: &AppState, limit: usize) -> ApiResult<usize> {
    let now = now_rfc3339();
    let due = state.evidence().purge_due(&now, limit).await?;
    if due.is_empty() {
        return Ok(0);
    }
    munarium_store_pg::original_writers::run(state.pg_pool(), purge_due(state, due, now)).await
}

async fn purge_due(state: &AppState, due: Vec<EvidenceArtifact>, now: String) -> ApiResult<usize> {
    let mut purged = 0usize;
    for artifact in due {
        let key = match SourceKey::new(
            &artifact.tenant,
            &artifact.blob_path,
            trim_hash(&artifact.manifest.artifact_hash),
        ) {
            Ok(k) => k,
            Err(e) => {
                // A row whose blob path cannot form a key is a data problem,
                // not a reason to abandon the sweep — the remaining artifacts
                // still have a retention obligation.
                tracing::error!(
                    evidence_id = %artifact.evidence_id,
                    error = %e,
                    "evidence purge: unusable blob path; skipping this artifact"
                );
                continue;
            }
        };
        if let Some(pool) = state.pg_pool() {
            if munarium_store_pg::evidence::move_purge_pending(
                pool,
                &artifact.tenant,
                &artifact.evidence_id,
            )
            .await?
            {
                continue;
            }
        }
        munarium_store_pg::original_writers::before_io(
            state.pg_pool(),
            &key,
            state.source_store().store_identity(),
        )
        .await?;
        if let Some(pool) = state.pg_pool() {
            if munarium_store_pg::evidence::move_purge_pending(
                pool,
                &artifact.tenant,
                &artifact.evidence_id,
            )
            .await?
            {
                continue;
            }
        }

        if let Err(e) = state.source_store().delete(&key).await {
            tracing::warn!(
                evidence_id = %artifact.evidence_id,
                error = %e,
                "evidence purge: byte delete failed; leaving the row due so the next sweep retries"
            );
            continue;
        }
        state.evidence_tables.discard(&key);
        match state
            .evidence()
            .mark_purged(&artifact.tenant, &artifact.evidence_id, &now)
            .await
        {
            Ok(true) => purged += 1,
            // Another instance won the row. Its bytes are gone either way.
            Ok(false) => {}
            Err(e) => tracing::warn!(
                evidence_id = %artifact.evidence_id,
                error = %e,
                "evidence purge: bytes deleted but the row was not marked; the next sweep will finish it"
            ),
        }
    }
    Ok(purged)
}

/// How many artifacts one sweep will consider. Bounded so a deployment that
/// has just switched retention on does not try to delete a decade at once.
pub const PURGE_BATCH: usize = 500;

/// `DELETE /v1/evidence/{id}` — purge one artifact's bytes now.
///
/// The operator-facing twin of the janitor, and the reason `evidence-on-hold`
/// is a reachable refusal rather than dead vocabulary: an artifact under legal
/// hold refuses deletion here, which is the whole point of a hold.
///
/// The metadata row survives with `purged_at`, so every citation to this
/// artifact keeps resolving — as `evidence-expired`, an honest statement about
/// retention, rather than `not-found`, which would read as though the citation
/// had been fabricated.
///
/// A purged artifact goes through the same steps and answers `false`. Its bytes
/// can be there again if the object store came back from an older copy than the
/// database, and no sweep looks at a purged row.
pub async fn op_purge(state: &AppState, tenant: &str, evidence_id: &str) -> ApiResult<bool> {
    munarium_store_pg::original_writers::run(
        state.pg_pool(),
        purge_admitted(state, tenant, evidence_id),
    )
    .await
}

/// The bytes of a move are at two places until the old one is retired. A later
/// cleanup finishes a live row. It passes over a purged row, so that one is not
/// accepted here.
async fn refuse_second_location(
    state: &AppState,
    tenant: &str,
    evidence_id: &str,
    purged: bool,
) -> ApiResult<()> {
    use munarium_store_pg::evidence::{manual_move_purge_pending, move_purge_pending};
    let Some(pool) = state.pg_pool() else {
        return Ok(());
    };
    if purged && move_purge_pending(pool, tenant, evidence_id).await? {
        return Err(ApiError::Mesh(KernelError::InvalidInput(
            "the evidence is purged, but a move of its bytes is still open. The database and \
             the object stores do not belong together; reconcile them before you delete again"
                .into(),
        )));
    }
    if !purged && manual_move_purge_pending(pool, tenant, evidence_id).await? {
        return Err(ApiError::Custom(CustomError::evidence_delete_retry()));
    }
    Ok(())
}

async fn purge_admitted(state: &AppState, tenant: &str, evidence_id: &str) -> ApiResult<bool> {
    let Some(artifact) = state.evidence().get(tenant, evidence_id).await? else {
        return Err(ApiError::Mesh(KernelError::NotFound {
            kind: "evidence",
            id: evidence_id.to_string(),
        }));
    };
    if artifact
        .manifest
        .retention
        .as_ref()
        .is_some_and(|r| r.legal_hold)
    {
        return Err(ApiError::Custom(CustomError::evidence_on_hold(evidence_id)));
    }
    let purged = artifact.state == EvidenceState::Purged;
    let key = SourceKey::new(
        tenant,
        &artifact.blob_path,
        trim_hash(&artifact.manifest.artifact_hash),
    )
    .map_err(ApiError::Mesh)?;
    refuse_second_location(state, tenant, evidence_id, purged).await?;
    munarium_store_pg::original_writers::before_io(
        state.pg_pool(),
        &key,
        state.source_store().store_identity(),
    )
    .await?;
    refuse_second_location(state, tenant, evidence_id, purged).await?;

    state.source_store().delete(&key).await?;
    state.evidence_tables.discard(&key);
    Ok(state
        .evidence()
        .mark_purged(tenant, evidence_id, &now_rfc3339())
        .await?)
}

/// `POST /v1/evidence/{id}/legal-hold` — place or lift a hold.
///
/// A hold blocks deletion and nothing else. Reads stay governed by the
/// authorization class exactly as before: an instruction to preserve evidence
/// that also hid it would be a strange instruction.
pub async fn op_set_legal_hold(
    state: &AppState,
    tenant: &str,
    evidence_id: &str,
    hold: bool,
) -> ApiResult<()> {
    if !state
        .evidence()
        .set_legal_hold(tenant, evidence_id, hold)
        .await?
    {
        return Err(ApiError::Mesh(KernelError::NotFound {
            kind: "evidence",
            id: evidence_id.to_string(),
        }));
    }
    Ok(())
}

/// Shared by the routes: the evidence plane's entry check.
pub async fn evidence_access(
    state: &Arc<AppState>,
    headers: &axum::http::HeaderMap,
    uid: &str,
) -> ApiResult<munarium_access::AccessCtx> {
    crate::rest::data_plane_access(state, headers, uid, munarium_access::SCOPE_EVIDENCE).await
}

/// The entry check for the two READ handlers (manifest and rows): the v1.4
/// `evidence` scope, or the additive read-only `evidence_read` grant
/// (ClearView A4). Sealing, upload and commit keep `evidence_access`, so the
/// read-only grant can never write. Domination, tenant and retention are
/// checked per artifact by the operations exactly as before.
pub async fn evidence_read_access(
    state: &Arc<AppState>,
    headers: &axum::http::HeaderMap,
    uid: &str,
) -> ApiResult<munarium_access::AccessCtx> {
    crate::rest::data_plane_access_any(
        state,
        headers,
        uid,
        &[
            munarium_access::SCOPE_EVIDENCE,
            munarium_access::SCOPE_EVIDENCE_READ,
        ],
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_paths_live_under_the_reserved_prefix() {
        let p = blob_path("ev-123");
        assert!(p.starts_with(EVIDENCE_PATH_PREFIX));
        assert_eq!(p, "evidence/ev-123");
    }

    #[test]
    fn the_stored_hash_drops_the_algorithm_prefix() {
        assert_eq!(trim_hash("sha256:abc"), "abc");
        assert_eq!(trim_hash("abc"), "abc");
    }
}
