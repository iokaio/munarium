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
use munarium_core::evidence_csv::VerifiedCsvTable;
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
fn verify_bytes(manifest: &EvidenceManifest, bytes: &[u8]) -> ApiResult<()> {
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
    bytes: bytes::Bytes,
    limit: usize,
) -> ApiResult<Box<dyn VerifiedWrite + 'a>> {
    let actual = bytes.len() as u64;
    let refusal = |error| match error {
        SourceWriteError::Length(_) => length_mismatch(manifest, actual),
        SourceWriteError::Digest(digest) => hash_mismatch(manifest, &digest),
        SourceWriteError::Store(error) => ApiError::Mesh(error),
    };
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
    stage.write_chunk(bytes).await.map_err(refusal)?;
    stage.verify().map_err(refusal)
}

/// `POST /v1/evidence` — inline seal, or issue an upload grant.
pub async fn op_seal(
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
            let ready =
                stage_bytes(state, &manifest, &key, bytes.into(), INLINE_SEAL_MAX_BYTES).await?;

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
pub async fn op_put_bytes(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    evidence_id: &str,
    grant_id: &str,
    bytes: bytes::Bytes,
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
    let len = bytes.len();
    let ready = stage_bytes(state, &artifact.manifest, &key, bytes, MAX_ARTIFACT_BYTES).await?;

    // A refusal to allocate the storage copy must not spend a grant.
    let _store = state.memory.reserve(len)?;
    let spent = evidence
        .consume_grant(tenant, evidence_id, grant_id, &now_rfc3339())
        .await?;
    if spent.is_none() {
        return Err(ApiError::Custom(CustomError::evidence_grant_invalid()));
    }

    let ticket = munarium_store_pg::quota::current();
    ready.finish().await?;
    if let Some(ticket) = ticket {
        crate::quotas::bytes::finish_grant(
            state,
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
    row_from: Option<i64>,
    row_limit: Option<i64>,
    mcp_invocation_id: Option<&str>,
) -> ApiResult<(EvidenceArtifact, crate::body_budget::Reservation)> {
    let tenant = &access.tenant_id;
    let evidence = state.evidence();

    let mut audit = EvidenceAccess {
        evidence_id: evidence_id.to_string(),
        tenant: tenant.to_string(),
        uid: access.uid.clone(),
        kind: kind.to_string(),
        row_from,
        row_limit,
        outcome: "denied".into(),
        at: now_rfc3339(),
        mcp_invocation_id: mcp_invocation_id.map(str::to_string),
    };

    let found = evidence.get(tenant, evidence_id).await?;
    let Some(artifact) = found else {
        // Deliberately NOT audited: there is no artifact to attach the row to,
        // and recording every miss would let an unauthenticated scan fill the
        // table. A 404 here is also the honest answer — the id does not exist
        // in this tenant.
        return Err(ApiError::Mesh(KernelError::NotFound {
            kind: "evidence",
            id: evidence_id.to_string(),
        }));
    };

    if let Err(error) = readable(&artifact, access) {
        if matches!(&error, ApiError::Custom(e) if e.slug == "evidence-expired") {
            audit.outcome = "expired".into();
        }
        let _ = evidence.record_access(&audit).await;
        return Err(error);
    }
    // A successful access record is an effect. Admit the verified CSV
    // read first. MCP already has a durable invocation at this point.
    let bytes = if kind == "rows" {
        artifact.manifest.bytes_len as usize
    } else {
        0
    };
    let memory = if mcp_invocation_id.is_some() {
        state.memory.reply(if bytes > crate::body_budget::SMALL {
            bytes.saturating_mul(2)
        } else {
            0
        })
    } else {
        state.memory.copies(bytes, 2)?
    };
    audit.outcome = "ok".into();
    evidence.record_access(&audit).await?;
    Ok((artifact, memory))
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
    let (artifact, _) = resolve_readable(
        state,
        access,
        evidence_id,
        "manifest",
        None,
        None,
        mcp_invocation_id,
    )
    .await?;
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
    crate::body_budget::Reservation,
)> {
    let limit =
        crate::limit_notice::adjust(munarium_limits::Limit::EvidenceRows, limit as i128) as usize;
    let row_from = i64::try_from(from)
        .map_err(|_| KernelError::InvalidInput("row from exceeds signed-64 range".into()))?;
    let row_limit = i64::try_from(limit)
        .map_err(|_| KernelError::InvalidInput("row limit exceeds signed-64 range".into()))?;
    let (artifact, read_memory) = resolve_readable(
        state,
        access,
        evidence_id,
        "rows",
        Some(row_from),
        Some(row_limit),
        mcp_invocation_id,
    )
    .await?;

    if artifact.manifest.media_type != MEDIA_TYPE_CSV {
        return Err(ApiError::Mesh(KernelError::InvalidInput(format!(
            "rows are served for '{MEDIA_TYPE_CSV}' artifacts only; this artifact is '{}'. \
             Its bytes are sealed and replayable, but this server does not decode them",
            artifact.manifest.media_type
        ))));
    }

    let columns: Vec<&str> = artifact
        .manifest
        .schema
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    validate_unique_column_names(&columns)?;

    let key = SourceKey::new(
        &access.tenant_id,
        &artifact.blob_path,
        trim_hash(&artifact.manifest.artifact_hash),
    )
    .map_err(ApiError::Mesh)?;
    let table = state
        .evidence_rows
        .read(state, key, &artifact.manifest, columns.len())
        .await?;
    drop(read_memory);
    let page_memory = state.memory.reply(table.page_bytes(from, limit, &columns));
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

#[derive(Default)]
pub(crate) struct EvidenceRowCache {
    tables: std::sync::Mutex<CachedTables>,
    // Only one cold read and verification at a time, while cache hits take
    // the shorter tables lock and proceed independently of a cold read.
    cold_read: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct CachedTables {
    // Least recently used first. The index is intentionally small.
    tables: std::collections::VecDeque<(SourceKey, Arc<VerifiedCsvTable>)>,
    purge_generation: u64,
    bytes: usize,
}

const CSV_CACHE_ENTRIES: usize = 16;
pub(crate) const CSV_CACHE_BYTES: usize = MAX_ARTIFACT_BYTES + 32 * 1024 * 1024;

impl CachedTables {
    fn get(&mut self, key: &SourceKey) -> Option<Arc<VerifiedCsvTable>> {
        let index = self.tables.iter().position(|(stored, _)| stored == key)?;
        let entry = self.tables.remove(index)?;
        let table = Arc::clone(&entry.1);
        self.tables.push_back(entry);
        Some(table)
    }

    fn insert(&mut self, key: SourceKey, table: Arc<VerifiedCsvTable>, generation: u64) {
        let size = table.resident_bytes();
        if generation != self.purge_generation || size > CSV_CACHE_BYTES {
            return;
        }
        let mut used = size
            + self
                .tables
                .iter()
                .map(|(_, entry)| entry.resident_bytes())
                .sum::<usize>();
        while self.tables.len() == CSV_CACHE_ENTRIES || used > CSV_CACHE_BYTES {
            let Some((_, removed)) = self.tables.pop_front() else {
                return;
            };
            used -= removed.resident_bytes();
        }
        self.tables.push_back((key, table));
        self.bytes = used;
    }
}

impl EvidenceRowCache {
    pub(crate) fn occupancy(&self) -> (usize, usize) {
        let tables = self.tables();
        (tables.tables.len(), tables.bytes)
    }

    fn tables(&self) -> std::sync::MutexGuard<'_, CachedTables> {
        self.tables
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn read(
        &self,
        state: &AppState,
        key: SourceKey,
        manifest: &EvidenceManifest,
        width: usize,
    ) -> ApiResult<Arc<VerifiedCsvTable>> {
        if let Some(table) = self.tables().get(&key) {
            return Ok(table);
        }
        let _cold_read = self.cold_read.lock().await;
        let generation = {
            let mut tables = self.tables();
            if let Some(table) = tables.get(&key) {
                return Ok(table);
            }
            tables.purge_generation
        };

        let bytes = state.source_store().get(&key).await?;
        verify_bytes(manifest, &bytes)?;
        let table = Arc::new(
            VerifiedCsvTable::parse(bytes, width)
                .map_err(|detail| ApiError::Custom(CustomError::evidence_malformed(detail)))?,
        );
        self.tables().insert(key, Arc::clone(&table), generation);
        Ok(table)
    }

    fn discard(&self, key: &SourceKey) {
        let mut tables = self.tables();
        // A read already loading bytes when a purge occurs may finish, but
        // it cannot put its table back into the cache after invalidation.
        tables.purge_generation = tables.purge_generation.wrapping_add(1);
        let mut bytes = tables.bytes;
        tables.tables.retain(|(stored, table)| {
            if stored == key {
                bytes -= table.resident_bytes();
                return false;
            }
            true
        });
        tables.bytes = bytes;
    }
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
        if let Err(e) = state.source_store().delete(&key).await {
            tracing::warn!(
                evidence_id = %artifact.evidence_id,
                error = %e,
                "evidence purge: byte delete failed; leaving the row due so the next sweep retries"
            );
            continue;
        }
        state.evidence_rows.discard(&key);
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
pub async fn op_purge(state: &AppState, tenant: &str, evidence_id: &str) -> ApiResult<bool> {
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
    if artifact.state == EvidenceState::Purged {
        return Ok(false);
    }
    let key = SourceKey::new(
        tenant,
        &artifact.blob_path,
        trim_hash(&artifact.manifest.artifact_hash),
    )
    .map_err(ApiError::Mesh)?;
    state.source_store().delete(&key).await?;
    state.evidence_rows.discard(&key);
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

    #[test]
    fn evidence_cache_evicts_least_recently_used_at_entry_bound() {
        let mut cache = CachedTables::default();
        let make_key = |i: usize| {
            SourceKey::new(
                "tenant-default",
                &format!("evidence/ev-{i}"),
                &format!("{i:064x}"),
            )
            .unwrap()
        };
        let make_table = || Arc::new(VerifiedCsvTable::parse(b"a\n1\n".to_vec(), 1).unwrap());

        for i in 0..CSV_CACHE_ENTRIES {
            cache.insert(make_key(i), make_table(), 0);
        }
        assert_eq!(cache.tables.len(), CSV_CACHE_ENTRIES);
        // Touch entry 0 so entry 1 becomes least recently used.
        assert!(cache.get(&make_key(0)).is_some());
        cache.insert(make_key(CSV_CACHE_ENTRIES), make_table(), 0);
        assert_eq!(cache.tables.len(), CSV_CACHE_ENTRIES);
        assert!(cache.get(&make_key(0)).is_some());
        assert!(cache.get(&make_key(1)).is_none());
        assert!(cache.get(&make_key(CSV_CACHE_ENTRIES)).is_some());
        let bytes = make_table().resident_bytes();
        let rows = EvidenceRowCache::default();
        *rows.tables() = cache;
        assert_eq!(
            rows.occupancy(),
            (CSV_CACHE_ENTRIES, CSV_CACHE_ENTRIES * bytes)
        );
        rows.discard(&make_key(0));
        rows.tables().insert(make_key(0), make_table(), 0);
        let left = CSV_CACHE_ENTRIES - 1;
        assert_eq!(rows.occupancy(), (left, left * bytes));
    }
}
