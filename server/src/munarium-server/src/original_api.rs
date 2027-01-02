// SPDX-License-Identifier: Apache-2.0
//! Resolve a document pin under today's authorization before opening its bytes.
mod body;
use crate::{
    error::{ApiError, CustomError},
    governance_api,
    middleware::Uid,
    query_api,
    state::AppState,
};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    Extension,
};
use munarium_core::{retrieval::SourceInfo, sources::SourceKey, KernelError};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
pub struct OriginalQuery {
    pub index_version: String,
    pub publication_id: Option<String>,
    pub effective_on: Option<String>,
    /// Single bytes range, equivalent to the Range header. Supply only one.
    pub range: Option<String>,
}

fn hidden() -> ApiError {
    KernelError::NotFound {
        kind: "original",
        id: "unavailable".into(),
    }
    .into()
}
fn expired() -> ApiError {
    let mut problem = CustomError::evidence_expired("");
    problem.detail = "The cited original is no longer available.".into();
    ApiError::Custom(problem)
}
fn damaged() -> ApiError {
    ApiError::Custom(CustomError::evidence_hash_mismatch(
        "Original length or SHA-256 differs from its recorded version.".into(),
    ))
}
fn unavailable() -> ApiError {
    KernelError::Storage("original unavailable".into()).into()
}
fn read_error(e: KernelError) -> ApiError {
    if matches!(e, KernelError::NotFound { .. })
        || crate::error::problem_slug(&e) == "source-denied"
    {
        expired()
    } else {
        unavailable()
    }
}

struct Pin {
    collection: String,
    source: String,
    hash: String,
    query: OriginalQuery,
}

#[derive(Clone, PartialEq)]
struct Authority {
    parent: String,
    member: String,
    publication: Option<String>,
    revision: i64,
}

// Old references name the member only. Resolve its parent from the latest
// policy even for withdrawn publications. Never retry as an ordinary read
// when a publication is ineligible or when more than one pin matches.
impl Pin {
    async fn authorize(
        &self,
        state: &Arc<AppState>,
        access: &munarium_access::AccessCtx,
        resolved: &mut Option<Authority>,
    ) -> Result<(Authority, SourceInfo), ApiError> {
        let tenant = access.tenant_id.as_str();
        let pool = crate::runbooks_api::pool(state)?;
        let retrieval = state.retrieval_for(tenant)?;
        // A policy on the member may govern other documents. Count only
        // matching publications. Keep nonmatching pins behind exact matches
        // so a different index cannot turn a governed file into a direct read.
        let parents: Vec<(String, bool)> = sqlx::query_as(
            "SELECT collection_id,
                    bool_or(p->>'index_version'=$5 AND ($6::text IS NULL OR p->>'id'=$6)) AS exact
             FROM (
                SELECT DISTINCT ON(collection_id) collection_id, policy
                FROM collection_governance WHERE tenant_id=$1 ORDER BY collection_id, revision DESC
             ) latest CROSS JOIN LATERAL jsonb_array_elements(policy->'publications') p
             WHERE (collection_id=$2 OR p->>'collection'=$2)
               AND p->>'source_id'=$3 AND p->>'source_content_hash'=$4
             GROUP BY collection_id ORDER BY exact DESC LIMIT 2",
        )
        .bind(tenant)
        .bind(&self.collection)
        .bind(&self.source)
        .bind(&self.hash)
        .bind(&self.query.index_version)
        .bind(&self.query.publication_id)
        .fetch_all(pool)
        .await
        .map_err(|_| unavailable())?;
        let parent = match parents.as_slice() {
            [] => &self.collection,
            [(only, true)] | [(only, true), (_, false)] => only,
            _ => return Err(hidden()),
        };
        let info = retrieval
            .collection_by_id(parent)
            .await
            .map_err(|e| match e {
                KernelError::NotFound { .. } => hidden(),
                _ => unavailable(),
            })?;
        if info.status != "active" || !access.permits(info.access_level, &info.compartments) {
            return Err(hidden());
        }
        let mut authority = Authority {
            parent: parent.clone(),
            member: parent.clone(),
            publication: None,
            revision: 0,
        };
        if let Some(policy) = governance_api::load(state, tenant, parent).await? {
            let mut matching = policy.publications.iter().filter(|p| {
                (parent == &self.collection || p.collection == self.collection)
                    && p.source_id == self.source
                    && p.source_content_hash == self.hash
                    && p.index_version == self.query.index_version
                    && self
                        .query
                        .publication_id
                        .as_ref()
                        .is_none_or(|id| id == &p.id)
            });
            let publication = matching.next().ok_or_else(hidden)?;
            if matching.next().is_some() {
                return Err(hidden());
            }
            authority.member = publication.collection.clone();
            authority.publication = Some(publication.id.clone());
            authority.revision = policy.revision;
            // Keep the identity for the audit even if a later check refuses.
            *resolved = Some(authority.clone());
            if publication.state == "withdrawn" {
                return Err(expired());
            }
            let authorized = query_api::publication_for(
                state,
                access,
                parent,
                &publication.id,
                &query_api::PublicationDate {
                    effective_on: self.query.effective_on.clone(),
                },
            )
            .await
            .map_err(|e| match e {
                ApiError::Mesh(err) if crate::error::problem_slug(&err) == "source-denied" => {
                    expired()
                }
                ApiError::Mesh(KernelError::NotFound { .. } | KernelError::Forbidden(_)) => {
                    hidden()
                }
                other => other,
            })?;
            if &authorized != publication {
                return Err(hidden());
            }
        } else if parent != &self.collection
            || self.query.publication_id.is_some()
            || self.query.effective_on.is_some()
        {
            return Err(hidden());
        }
        // Never use a current path binding or a digest alone as index proof.
        let indexed: bool = sqlx::query_scalar(
          "SELECT EXISTS(SELECT 1 FROM index_versions i WHERE i.tenant_id=$1 AND i.collection_id=$2
           AND i.id=$3 AND i.activated_at IS NOT NULL AND (
              EXISTS(SELECT 1 FROM collection_chunks c WHERE c.tenant_id=$1 AND c.collection_id=$2
                 AND c.index_version_id=ANY(ARRAY[$3,(SELECT passage_base($1,$3))])
                 AND c.source_id=$4 AND c.source_hash=$5
                 AND (c.index_version_id=$3 OR NOT EXISTS(SELECT 1 FROM index_version_replaced r
                    WHERE r.tenant_id=$1 AND r.index_version_id=$3 AND r.source_id=$4)))
              OR EXISTS(SELECT 1 FROM index_source_outcomes WHERE tenant_id=$1
                 AND index_version_id=$3 AND source_id=$4 AND source_hash=$5)))")
        .persistent(munarium_store_pg::session::named()).bind(tenant)
        .bind(&authority.member)
        .bind(&self.query.index_version)
        .bind(&self.source)
        .bind(&self.hash)
        .fetch_one(pool)
        .await
        .map_err(|_| unavailable())?;
        if !indexed {
            return Err(hidden());
        }
        retrieval
            .assert_scope_readable("collection", &authority.member)
            .await
            .map_err(read_error)?;
        retrieval
            .assert_collection_version_readable(&authority.member, &self.query.index_version)
            .await
            .map_err(read_error)?;
        let source = retrieval
            .source_info(&self.source)
            .await
            .map_err(read_error)?;
        if source.content_hash != self.hash
            || (source.storage_backend != state.source_store().backend_id()
                && !munarium_store_pg::original_switch::paired(
                    pool,
                    tenant,
                    &self.source,
                    &self.hash,
                    state.source_store().store_identity(),
                )
                .await
                .map_err(|_| unavailable())?)
        {
            return Err(expired());
        }
        Ok((authority, source))
    }
}

fn safe_type(stored: &str) -> &str {
    let essence = stored.split(';').next().unwrap_or_default().trim();
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 127
            && s.as_bytes()[0].is_ascii_alphanumeric()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    if !stored.chars().any(char::is_control)
        && essence
            .split_once('/')
            .is_some_and(|(a, b)| valid(a) && valid(b))
    {
        essence
    } else {
        "application/octet-stream"
    }
}

fn range_error() -> ApiError {
    ApiError::Custom(CustomError {
        slug: "original-range",
        status: StatusCode::RANGE_NOT_SATISFIABLE,
        code: tonic::Code::OutOfRange,
        title: "invalid original range",
        detail: "Supply one satisfiable bytes range.".into(),
    })
}

impl Pin {
    async fn prepare(
        &self,
        state: &Arc<AppState>,
        headers: &HeaderMap,
        uid: &str,
        access: &munarium_access::AccessCtx,
        resolved: &mut Option<Authority>,
    ) -> Result<Response, ApiError> {
        let tenant = access.tenant_id.as_str();
        let (before, source) = self.authorize(state, access, resolved).await?;
        let len = source.bytes_len;
        let mut ranges = headers.get_all("range").iter();
        let range = match (ranges.next(), self.query.range.as_deref()) {
            (Some(value), None) if ranges.next().is_none() => {
                Some(value.to_str().map_err(|_| range_error())?)
            }
            (None, value) => value,
            _ => return Err(range_error()),
        };
        let part = match range {
            Some(value) => body::select(value, len).ok_or_else(range_error)?,
            None => 0..len,
        };
        let key =
            SourceKey::new(tenant, &source.filename, &self.hash).map_err(|_| unavailable())?;
        if key.source_id() != self.source
            || munarium_core::sources::refuse_reserved_document_path(&key.path).is_err()
        {
            return Err(hidden());
        }
        let retrieval = state.retrieval_for(tenant)?;
        let verified = body::Verified::open(
            retrieval.reference().source_store().as_ref(),
            &key,
            len,
            part.clone(),
            &state.download_disk,
        )
        .await?;
        // The whole document was read and hashed since the first decision, which
        // can take minutes. A withdrawn token, a lost permission, a withdrawn
        // publication or a retention decision made in between applies here.
        let access =
            crate::rest::data_plane_access(state, headers, uid, munarium_access::SCOPE_QUERY)
                .await?;
        if access.tenant_id != tenant {
            return Err(hidden());
        }
        let (after, current) = self.authorize(state, &access, &mut None).await?;
        if before != after || current.filename != source.filename || current.bytes_len != len {
            return Err(hidden());
        }
        let mut builder = Response::builder()
            .header("content-type", safe_type(&current.media_type))
            .header(
                "content-disposition",
                "attachment; filename=\"original.bin\"",
            )
            .header("x-content-type-options", "nosniff")
            .header("content-security-policy", "default-src 'none'; sandbox")
            .header("cache-control", "private, no-store")
            .header("accept-ranges", "bytes")
            .header("content-length", part.end - part.start)
            .header("x-content-sha256", &verified.digest);
        if range.is_some() {
            builder = builder.status(StatusCode::PARTIAL_CONTENT).header(
                "content-range",
                format!("bytes {}-{}/{len}", part.start, part.end - 1),
            );
        }
        let response = builder
            .body(Body::from_stream(verified))
            .map_err(|_| unavailable())?;
        Ok(response)
    }
}

pub const ROUTE: &str = "/v1.2/collections/{id}/originals/{source_id}/{sha256}";

/// Download a cited original. The SHA-256 response header covers only the
/// returned bytes. The path digest always pins the complete document.
#[utoipa::path(get,path="/v1.2/collections/{id}/originals/{source_id}/{sha256}",
    params(("id"=String,Path),("source_id"=String,Path),("sha256"=String,Path),
        ("Range"=Option<String>,Header),OriginalQuery),
    responses(
        (status=200, description="Original attachment with stored media type",body=Vec<u8>,content_type="application/octet-stream",headers(("X-Content-Sha256"=String))),
        (status=206, description="Single verified byte range",body=Vec<u8>,content_type="application/octet-stream",headers(("Content-Range"=String),("X-Content-Sha256"=String))),
        (status=404,description="Original unavailable"),(status=409,description="Stored digest mismatch"),
        (status=410,description="Original expired"),(status=416,description="Unsatisfiable range"),
        (status=503,description="Temporary download disk budget exhausted")),tag="answers")]
pub async fn download_original(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<Extension<Uid>>,
    Path((collection, source, hash)): Path<(String, String, String)>,
    Query(query): Query<OriginalQuery>,
) -> Result<Response, ApiError> {
    let uid = crate::middleware::uid_or_anonymous(uid.as_ref());
    let access =
        crate::rest::data_plane_access(&state, &headers, &uid, munarium_access::SCOPE_QUERY)
            .await?;
    let pin = Pin {
        collection,
        source,
        hash,
        query,
    };
    let mut resolved = None;
    let result = pin
        .prepare(&state, &headers, &uid, &access, &mut resolved)
        .await;
    let authority = resolved.as_ref();
    let outcome = match &result {
        Ok(_) => "authorized",
        Err(ApiError::Custom(e)) => e.slug,
        Err(ApiError::Mesh(e)) => crate::error::problem_slug(e),
    };
    let range = pin
        .query
        .range
        .as_deref()
        .or_else(|| headers.get("range")?.to_str().ok());
    sqlx::query("INSERT INTO original_reads
         (tenant_id,uid,collection_id,index_version,source_id,source_hash,publication_id,requested_range,outcome)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(&access.tenant_id)
        .bind(&access.uid)
        .bind(authority.map_or(&pin.collection, |a| &a.parent))
        .bind(&pin.query.index_version)
        .bind(&pin.source)
        .bind(&pin.hash)
        .bind(authority.and_then(|a| a.publication.as_ref()))
        .bind(range)
        .bind(outcome)
        .execute(crate::runbooks_api::pool(&state)?)
        .await
        .map_err(|_| unavailable())?;
    result
}
