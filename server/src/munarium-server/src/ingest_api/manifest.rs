// SPDX-License-Identifier: Apache-2.0
//! Manifests received in numbered parts. No header is ever published to
//! bulk_uploads, whose original readers assume the list is already fixed.
use super::*;
use munarium_limits::Limit;
use munarium_store_pg::bulk::{self, locked};
pub(super) use munarium_store_pg::bulk::{counts, expire, mark};

pub(super) fn multipart(id: &str) -> bool {
    id.starts_with("blkp-")
}

pub(crate) fn configured_total() -> munarium_core::Result<u64> {
    let value = crate::settings::values::BULK_SESSION_DOCUMENTS
        .read()
        .map_err(KernelError::InvalidInput)?;
    Limit::BulkSessionDocuments.check(value).map_err(|e| {
        KernelError::InvalidInput(format!(
            "{}: {e}",
            crate::settings::BULK_SESSION_DOCUMENTS.name
        ))
    })?;
    Ok(value)
}

type Progress = dto::BulkManifestProgress;

fn progress(id: &str, status: &str, total: i32, received: i32) -> Progress {
    Progress {
        bulk_id: id.into(),
        status: status.into(),
        total: total as u64,
        received: received as u64,
    }
}

// Take a permit *before* checking out a connection for any header lock,
// including the read lock used for status and the update used for expiry.
// Otherwise waiters could occupy every connection needed by put_source
// while the writer holds the header. The pool has at least two connections.
pub(super) async fn header_permit(state: &AppState) -> ApiResult<tokio::sync::SemaphorePermit<'_>> {
    state
        .bulk_writers
        .acquire()
        .await
        .map_err(|_| invalid("bulk uploads are shutting down"))
}

async fn open(
    state: &AppState,
    access: &AccessCtx,
    req: dto::BulkManifestRequest,
) -> ApiResult<Progress> {
    Limit::BulkSessionDocuments
        .check(req.total)
        .map_err(invalid)?;
    if req.total > state.bulk_session_documents {
        return Err(invalid(
            Limit::BulkSessionDocuments.refusal(state.bulk_session_documents, Some(req.total)),
        ));
    }
    // Before the first part, because an older Server would answer "not found"
    // to some of the parts of a long upload.
    if let Some(old) = crate::replica_fleet::without_bulk_parts(state).await? {
        return Err(invalid(format!(
            "a manifest in parts needs a Server that supports it on every replica. Replica {} on {}, version {}, does not. Finish the update, or send a manifest of up to {} documents in one request to POST /v1/ingest/bulk",
            old.replica_id,
            old.instance_id,
            old.version,
            Limit::BulkDocuments.max(),
        )));
    }
    let tenant = &access.tenant_id;
    let pool = crate::runbooks_api::pool(state)?;
    let _permit = header_permit(state).await?;
    let id = format!("blkp-{}", crate::runbooks_api::uuid_suffix());
    if !bulk::open(
        pool,
        tenant,
        &id,
        &access.uid,
        req.label.as_deref(),
        req.total as i32,
    )
    .await?
    {
        return Err(invalid("a tenant can have 4 unfinished manifests. Seal one or POST /v1/ingest/bulk/{bulk_id}/cancel"));
    }
    Ok(progress(&id, "collecting", req.total as i32, 0))
}

async fn close(
    state: &AppState,
    access: &AccessCtx,
    id: &str,
    cancel: bool,
) -> ApiResult<Progress> {
    let tenant = &access.tenant_id;
    let pool = crate::runbooks_api::pool(state)?;
    let _permit = header_permit(state).await?;
    let h = bulk::close(pool, tenant, id, cancel).await?;
    Ok(progress(id, &h.status, h.total, h.received))
}

// Lengths delimit even paths and media types containing line breaks.
fn digest(entries: &[ManifestFile]) -> String {
    let mut hash = sha2::Sha256::new();
    for (path, sha, len, media, date) in entries {
        for field in [path, sha, media] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field.as_bytes());
        }
        hash.update(len.to_be_bytes());
        // No path has this length, so a date cannot be read as the next entry.
        // A part without dates keeps the digest of earlier releases.
        if let Some(date) = date {
            hash.update(u64::MAX.to_be_bytes());
            hash.update(date.as_bytes());
        }
    }
    hex::encode(hash.finalize())
}

async fn append(
    state: &AppState,
    access: &AccessCtx,
    id: &str,
    req: dto::BulkPartRequest,
) -> ApiResult<Progress> {
    let entries = validate_manifest(&req.files)?;
    let number =
        i32::try_from(req.part).map_err(|_| invalid("part number exceeds signed-32 range"))?;
    let fingerprint = digest(&entries);
    let tenant = &access.tenant_id;
    let pool = crate::runbooks_api::pool(state)?;
    let _permit = header_permit(state).await?;
    expire(pool, tenant, Some(id)).await?;
    // Resolve runbooks before locking. No second pool connection is needed
    // while this transaction owns the session.
    let runbooks = load_matcher_runbooks(state, access).await?;
    let h = bulk::append(
        pool,
        tenant,
        id,
        number,
        &fingerprint,
        &entries,
        |name, media, sha| matcher_targets(&runbooks, access, name, media, sha).is_empty(),
    )
    .await?;
    Ok(progress(id, &h.status, h.total, h.received))
}

const PAGE: i64 = 1000;

#[derive(serde::Deserialize)]
pub struct NeededQuery {
    after: Option<String>,
    limit: Option<i64>,
}

async fn needed(
    state: &AppState,
    access: &AccessCtx,
    id: &str,
    q: NeededQuery,
) -> ApiResult<dto::BulkNeededPage> {
    let limit = q.limit.unwrap_or(PAGE);
    if !(1..=PAGE).contains(&limit) {
        return Err(invalid(format!("limit must be in 1..={PAGE}")));
    }
    if let Some(after) = &q.after {
        munarium_core::sources::validate_path(after)?;
    }
    let pool = crate::runbooks_api::pool(state)?;
    let tenant = &access.tenant_id;
    let session = load_bulk_session(state, pool, tenant, id).await?;
    if !multipart(id) || !matches!(session.status.as_str(), "open" | "completed") {
        return Err(invalid(
            "needed pages require a sealed, unexpired multipart manifest",
        ));
    }
    let mut names = bulk::needed(
        pool,
        tenant,
        id,
        q.after.as_deref().unwrap_or_default(),
        limit + 1,
    )
    .await?;
    let next_after = if names.len() > limit as usize {
        names.pop();
        names.last().cloned()
    } else {
        None
    };
    Ok(dto::BulkNeededPage {
        needed: names,
        next_after,
    })
}

pub(super) async fn status(
    state: &AppState,
    tenant: &str,
    id: &str,
    include_needed: bool,
    after: u32,
) -> ApiResult<dto::BulkStatusResponse> {
    let pool = crate::runbooks_api::pool(state)?;
    let _permit = header_permit(state).await?;
    expire(pool, tenant, Some(id)).await?;
    let mut tx = pool.begin().await.map_err(store_err)?;
    let bulk::Status {
        label,
        status,
        total,
        received,
        next_part: next,
        stored,
        skipped_existing: skipped,
        failed,
        created_at,
        expires_at,
        completed_at,
    } = bulk::status(&mut tx, tenant, id).await?;
    if include_needed {
        return Err(invalid(format!(
            "use GET /v1/ingest/bulk/{id}/needed for multipart sessions"
        )));
    }
    let collecting = status == "collecting";
    let mut next_parts_after = None;
    let mut part_sizes = None;
    if collecting {
        let sizes = bulk::part_sizes(&mut tx, tenant, id, after, PAGE).await?;
        let last = after.saturating_add(sizes.len() as u32);
        next_parts_after = (last < next as u32 - 1).then_some(last);
        part_sizes = Some(sizes.into_iter().map(|v| v as u32).collect());
    }
    let failures = bulk::failures(&mut tx, tenant, id, BULK_LIST_CAP as i64).await?;
    tx.commit().await.map_err(store_err)?;
    Ok(dto::BulkStatusResponse {
        bulk_id: id.into(),
        label,
        status,
        total: total as u64,
        received: Some(received as u64),
        next_part: collecting.then_some(next as u32),
        part_sizes,
        next_parts_after,
        stored: stored as u64,
        skipped_existing: skipped as u64,
        pending: (received - stored - skipped - failed) as u64,
        failed: failed as u64,
        failures: failures
            .into_iter()
            .map(|(filename, error)| dto::BulkFileErrorDto {
                filename,
                error: error.unwrap_or_default(),
            })
            .collect(),
        needed: None,
        created_at,
        expires_at,
        completed_at,
    })
}

pub(super) async fn complete(
    state: &AppState,
    tenant: &str,
    id: &str,
) -> ApiResult<dto::BulkCompleteResponse> {
    let pool = crate::runbooks_api::pool(state)?;
    let _permit = header_permit(state).await?;
    let bulk::Completion {
        done,
        total,
        stored,
        skipped,
        missing,
        missing_count,
        mismatched,
        mismatched_count,
    } = bulk::complete(pool, tenant, id, BULK_LIST_CAP).await?;
    Ok(dto::BulkCompleteResponse {
        bulk_id: id.into(),
        status: if done { "completed" } else { "incomplete" }.into(),
        total: total as u64,
        stored: stored as u64,
        skipped_existing: skipped as u64,
        missing,
        missing_count,
        mismatched,
        mismatched_count,
    })
}

// A multipart chunk owns the header until all file decisions commit.
// Retrying after rollback rechecks the bytes via the ordinary ingest path.
// Leave connections available to that path even when many chunks queue.
pub(super) async fn start_chunk<'a>(
    state: &'a AppState,
    pool: &sqlx::PgPool,
    tenant: &str,
    id: &str,
) -> ApiResult<(
    tokio::sync::SemaphorePermit<'a>,
    sqlx::Transaction<'static, sqlx::Postgres>,
)> {
    let permit = header_permit(state).await?;
    let mut tx = pool.begin().await.map_err(store_err)?;
    // The chunk keeps this transaction while it stores each file.
    munarium_store_pg::session::allow_idle(&mut tx, Some(std::time::Duration::from_secs(300)))
        .await
        .map_err(store_err)?;
    let h = locked(&mut tx, tenant, id).await?;
    if h.status != "open" {
        return Err(invalid(format!(
            "bulk session {id} is {}; chunks require an open session",
            h.status
        )));
    }
    Ok((permit, tx))
}

/// Start a multipart manifest with its declared document count.
#[utoipa::path(post, path = "/v1/ingest/bulk/manifest",
    request_body = dto::BulkManifestRequest,
    responses((status = 200, body = dto::BulkManifestProgress)),
    tag = "ingest")]
pub async fn bulk_manifest(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::BulkManifestRequest>,
) -> ApiResult<Json<dto::BulkManifestProgress>> {
    let access = auth_ingest(&state, &headers, &uid_of(uid.as_ref())).await?;
    Ok(Json(open(&state, &access, req).await?))
}

/// Append or replay a numbered manifest part (8 MiB JSON maximum).
#[utoipa::path(post, path = "/v1/ingest/bulk/{bulk_id}/parts",
    params(
        ("bulk_id" = String, Path, description = "multipart session")
    ),
    request_body = dto::BulkPartRequest,
    responses((status = 200, body = dto::BulkManifestProgress)),
    tag = "ingest")]
pub async fn bulk_parts(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::BulkPartRequest>,
) -> ApiResult<Json<dto::BulkManifestProgress>> {
    let access = auth_ingest(&state, &headers, &uid_of(uid.as_ref())).await?;
    Ok(Json(append(&state, &access, &id, req).await?))
}

/// Seal an exact manifest and start its seven-day upload period.
#[utoipa::path(post, path = "/v1/ingest/bulk/{bulk_id}/seal",
    params(
        ("bulk_id" = String, Path, description = "multipart session")
    ),
    responses((status = 200, body = dto::BulkManifestProgress)),
    tag = "ingest")]
pub async fn bulk_seal(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
) -> ApiResult<Json<dto::BulkManifestProgress>> {
    let access = auth_ingest(&state, &headers, &uid_of(uid.as_ref())).await?;
    Ok(Json(close(&state, &access, &id, false).await?))
}

/// Cancel an unfinished manifest and release its slot.
#[utoipa::path(post, path = "/v1/ingest/bulk/{bulk_id}/cancel",
    params(
        ("bulk_id" = String, Path, description = "multipart session")
    ),
    responses((status = 200, body = dto::BulkManifestProgress)),
    tag = "ingest")]
pub async fn bulk_cancel(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
) -> ApiResult<Json<dto::BulkManifestProgress>> {
    let access = auth_ingest(&state, &headers, &uid_of(uid.as_ref())).await?;
    Ok(Json(close(&state, &access, &id, true).await?))
}

/// Page through pending and failed filenames after sealing.
#[utoipa::path(get, path = "/v1/ingest/bulk/{bulk_id}/needed",
    params(
        ("bulk_id" = String, Path, description = "multipart session"),
        ("after" = Option<String>, Query, description = "last filename returned"),
        ("limit" = Option<i64>, Query, description = "1 to 1000")
    ),
    responses((status = 200, body = dto::BulkNeededPage)),
    tag = "ingest")]
pub async fn bulk_needed(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<NeededQuery>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
) -> ApiResult<Json<dto::BulkNeededPage>> {
    let access = auth_ingest(&state, &headers, &uid_of(uid.as_ref())).await?;
    Ok(Json(needed(&state, &access, &id, q).await?))
}
