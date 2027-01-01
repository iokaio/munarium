// SPDX-License-Identifier: Apache-2.0
//! The decisions of a request, read in one statement before its data. Each
//! request kind has one function here. The handler calls it once and passes
//! the result to the code that otherwise reads each decision itself.
//!
//! The statement runs on the primary in every request. Its result is used for
//! that request only, and the handler evaluates it in the order of the single
//! reads: the token, the collection and the caller's access, retention, the
//! index version. Checks of the documents in a result stay after the data.
use crate::error::ApiError;
use crate::rest::promote_auth_error;
use crate::state::{AppState, TOKEN_REVOKED_DETAIL};
use munarium_access::AccessCtx;
use munarium_core::{retrieval::SearchResult, KernelError};
use munarium_retrieval::{
    decisions::{CollectionDecision, SearchQuestion},
    inference::DocumentFilter,
    Retrieval, SearchExecution,
};
use std::sync::Arc;

type ApiResult<T> = Result<T, ApiError>;

/// The decisions of one search. The token has passed.
pub(crate) struct Search<'a> {
    state: &'a AppState,
    access: &'a AccessCtx,
    references: &'a [&'a str],
    collections: Vec<Vec<CollectionDecision>>,
    pin: Option<&'a str>,
}

/// Decide the token, and read the rest for the collections in `references`.
/// `pin` is the index version the caller supplied for the first one. Without
/// PostgreSQL nothing is read, and the search refuses in its usual place.
pub(crate) async fn search<'a>(
    state: &'a AppState,
    access: &'a AccessCtx,
    references: &'a [&'a str],
    pin: Option<&'a str>,
) -> ApiResult<Search<'a>> {
    let token = state.reads_revocation(&access.jti);
    // A text PostgreSQL cannot hold fails the whole statement, so the token
    // is then decided on its own, as for the token of an application.
    let unreadable = references.iter().chain(&pin).any(|s| s.contains('\0'));
    if !access.jti.is_empty() && (!token || unreadable) {
        state
            .check_revocation(access)
            .await
            .map_err(promote_auth_error)?;
    }
    let mut collections = Vec::new();
    if state.pg_pool().is_some() {
        let read = state
            .retrieval_for(&access.tenant_id)?
            .search_decisions(SearchQuestion {
                token: token.then_some(access.jti.as_str()),
                references,
                pin,
            })
            .await?;
        if read.token_withdrawn {
            return Err(promote_auth_error(KernelError::Unauthenticated(
                TOKEN_REVOKED_DETAIL.into(),
            )));
        }
        collections = read.collections;
    }
    Ok(Search {
        state,
        access,
        references,
        collections,
        pin,
    })
}

impl Search<'_> {
    /// The collection a reference names, if the caller may read it.
    pub(crate) fn collection(&self, reference: usize) -> ApiResult<&CollectionDecision> {
        self.collections
            .get(reference)
            .and_then(|named| named.first())
            .filter(|c| {
                c.info.status == "active"
                    && self
                        .access
                        .permits(c.info.access_level, &c.info.compartments)
            })
            // Same shape as a real miss: never reveal that a collection the
            // caller cannot clear exists.
            .ok_or_else(|| {
                ApiError::Mesh(KernelError::NotFound {
                    kind: "collection",
                    id: self.references[reference].to_owned(),
                })
            })
    }

    /// Search the first collection for a prepared query.
    pub(crate) async fn run(
        &self,
        retrieval: Retrieval,
        prepared: &munarium_core::retrieval::PreparedSearchQuery,
        filter: Option<&DocumentFilter>,
    ) -> ApiResult<(SearchResult, SearchExecution)> {
        let decided = self.collection(0)?;
        let governor = crate::inference::Governor {
            runtime: self.state.inference.clone(),
            tenant: self.access.tenant_id.clone(),
            decided: Some((decided.info.id.clone(), decided.binding.clone())),
        };
        Ok(retrieval
            .with_inference(Arc::new(governor))
            .search_decided(&decided.info.id, prepared, self.pin, &decided.index, filter)
            .await?)
    }
}
