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
use munarium_core::{retrieval::SearchResult, KernelError, Result};
use munarium_retrieval::{
    decisions::{CollectionDecision, IndexDecision, SearchQuestion},
    inference::DocumentFilter,
    Retrieval, SearchExecution,
};
use munarium_store_pg::turn_decisions::TurnDecisions;
use std::collections::HashMap;
use std::sync::Arc;

type ApiResult<T> = std::result::Result<T, ApiError>;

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
    let unstorable = references.iter().chain(&pin).any(|s| s.contains('\0'));
    let token = token(state, access, unstorable).await?;
    let mut collections = Vec::new();
    if state.pg_pool().is_some() {
        let read = state
            .retrieval_for(&access.tenant_id)?
            .search_decisions(SearchQuestion {
                token,
                references,
                pin,
            })
            .await?;
        refuse_withdrawn(read.token_withdrawn)?;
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

/// The token that the decision statement looks up, if its record decides. The
/// token of an application is decided here by its own reader. So is every
/// token when the request names something with a text that PostgreSQL cannot
/// hold: that fails the whole statement, and the token is decided first.
async fn token<'a>(
    state: &AppState,
    access: &'a AccessCtx,
    unstorable: bool,
) -> ApiResult<Option<&'a str>> {
    let looked_up = state.tokens.reads_record(&access.jti);
    if !access.jti.is_empty() && (!looked_up || unstorable) {
        state
            .check_revocation(access)
            .await
            .map_err(promote_auth_error)?;
    }
    Ok(looked_up.then_some(access.jti.as_str()))
}

fn refuse_withdrawn(withdrawn: bool) -> ApiResult<()> {
    if withdrawn {
        return Err(promote_auth_error(KernelError::Unauthenticated(
            TOKEN_REVOKED_DETAIL.into(),
        )));
    }
    Ok(())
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
            decided: [(decided.info.id.clone(), decided.binding.clone())].into(),
        };
        Ok(retrieval
            .with_inference(Arc::new(governor))
            .search_decided(
                &decided.info.id,
                prepared,
                self.pin,
                None,
                &decided.index,
                filter,
            )
            .await?)
    }
}

/// Decide the token of a session turn, and read the session, its runbook and
/// the retention of its earlier turns. `None` without PostgreSQL: the turn
/// refuses in its usual place.
pub(crate) async fn turn(
    state: &AppState,
    access: &AccessCtx,
    session: &str,
) -> ApiResult<Option<TurnDecisions>> {
    let token = token(state, access, session.contains('\0')).await?;
    let Some(pool) = state.pg_pool() else {
        return Ok(None);
    };
    let read =
        munarium_store_pg::turn_decisions::read(pool, &access.tenant_id, token, session).await?;
    refuse_withdrawn(read.token_withdrawn)?;
    Ok(Some(read))
}

/// The decisions about several collections of one request, by collection id.
pub(crate) struct Collections(HashMap<String, CollectionDecision>);

impl Collections {
    pub(crate) fn new(decided: Vec<CollectionDecision>) -> Self {
        Self(
            decided
                .into_iter()
                .map(|c| (c.info.id.clone(), c))
                .collect(),
        )
    }

    /// Read them for these ids. A collection that no longer exists is absent.
    pub(crate) async fn read(retrieval: &Retrieval, ids: &[&str]) -> Result<Self> {
        let read = retrieval.search_decisions(question(ids)).await?;
        Ok(Self::new(
            read.collections
                .into_iter()
                .zip(ids)
                .filter_map(|(named, id)| named.into_iter().find(|c| c.info.id == *id))
                .collect(),
        ))
    }

    /// The decision about a collection of this request.
    pub(crate) fn get(&self, id: &str) -> Result<&CollectionDecision> {
        self.0.get(id).ok_or_else(|| KernelError::NotFound {
            kind: "collection",
            id: id.to_owned(),
        })
    }

    pub(crate) fn index(&self, id: &str) -> Option<IndexDecision> {
        self.0.get(id).map(|c| c.index.clone())
    }

    /// A handle whose inference plans use the bindings of this read.
    pub(crate) fn plans(&self, state: &AppState, tenant: &str, retrieval: &Retrieval) -> Retrieval {
        let bindings = self.0.iter();
        retrieval
            .clone()
            .with_inference(Arc::new(crate::inference::Governor {
                runtime: state.inference.clone(),
                tenant: tenant.to_owned(),
                decided: bindings
                    .map(|(id, c)| (id.clone(), c.binding.clone()))
                    .collect(),
            }))
    }
}

/// The collections with these names, each in the place of its name.
pub(crate) async fn named(
    retrieval: &Retrieval,
    names: &[&str],
) -> Result<Vec<Option<CollectionDecision>>> {
    let read = retrieval.search_decisions(question(names)).await?;
    Ok(read
        .collections
        .into_iter()
        .zip(names)
        .map(|(found, name)| found.into_iter().find(|c| c.info.name == *name))
        .collect())
}

fn question<'a>(references: &'a [&'a str]) -> SearchQuestion<'a> {
    SearchQuestion {
        token: None,
        references,
        pin: None,
    }
}
