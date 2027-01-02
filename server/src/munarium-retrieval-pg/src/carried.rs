// SPDX-License-Identifier: Apache-2.0
//! Results of a paid service that an earlier index version already holds.
//!
//! A new extraction profile gives every exact index a new identity, so the
//! next requested build reads all documents again. That is free for local
//! extraction. Text that a document service recovered and vectors that an
//! embedding endpoint returned are taken from the earlier version instead.

use crate::{semantic, storage_err, PgRetrieval, LOCATED_VERSION, PREVIOUS_LOCATED_VERSION};
use munarium_core::docintel::DocumentIntelligence;
use munarium_core::Result;
use munarium_extract::{Extracted, ExtractionMethod, ExtractionStatus, Layout, Located};
pub(crate) use munarium_store_pg::carried::Scope;
use munarium_store_pg::carried::{
    copy_vectors, earlier_vectors, service_text, EarlierText, ServiceText, Vectors,
};
use munarium_store_pg::jobs::{lock_generation, JobFence, JobSignal};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// The source whose text a build needs, in the scope of that build.
pub(crate) struct CarriedSource<'a> {
    pub(crate) scope: Scope<'a>,
    pub(crate) source_id: &'a str,
    pub(crate) content_hash: &'a str,
    pub(crate) media_type: &'a str,
}

impl PgRetrieval {
    /// The text that a document service returned for these bytes, from the
    /// newest version that the previous profile built with otherwise equal
    /// settings. Local recognition is free and knows its pages, so a text with
    /// pages is read again. The chunks of a text without pages are contiguous,
    /// and the recorded digest proves that they are complete.
    pub(crate) async fn carried_service_text(
        &self,
        source: &CarriedSource<'_>,
    ) -> Result<Option<Located>> {
        let may_call =
            |provider: &Arc<dyn DocumentIntelligence>| provider.supports(source.media_type);
        if self.exact_max_chars.is_none() || !self.doc_intel.as_ref().is_some_and(may_call) {
            return Ok(None);
        }
        let extractors = self
            .extractor_version()
            .replace(LOCATED_VERSION, PREVIOUS_LOCATED_VERSION);
        let profile = self
            .extraction_reuse
            .then(|| self.extraction_profile(Some(PREVIOUS_LOCATED_VERSION)));
        let earlier = service_text(
            &self.pool,
            &ServiceText {
                tenant: &self.tenant_id,
                scope: source.scope,
                source_id: source.source_id,
                content_hash: source.content_hash,
                method: ExtractionMethod::Ocr.as_str(),
                status: ExtractionStatus::Ok.as_str(),
                extractors: &extractors,
                profile_sha256: profile.as_deref(),
            },
        )
        .await?;
        let Some(EarlierText {
            version,
            digest,
            text: Some(text),
        }) = earlier
        else {
            return Ok(None);
        };
        if Sha256::digest(text.as_bytes())[..] != digest[..] {
            // Some chunks are gone.
            return Ok(None);
        }
        tracing::info!(
            tenant = %self.tenant_id, source = %source.source_id, %version,
            "kept the text that a document service recovered for an earlier index version"
        );
        Ok(Some(Located::unknown(Extracted {
            text,
            status: ExtractionStatus::Ok,
            method: ExtractionMethod::Ocr,
            pages: Vec::new(),
            layout: Layout::None,
            note: Some(format!("text kept from index version {version}")),
            failure: None,
        })))
    }

    /// Copy the vectors of chunks that an earlier version of this collection
    /// holds with the same text in the same vector space. Returns how many.
    /// The endpoint then embeds only the chunks that are new. Like the vectors
    /// that are written later, each part commits only under a current claim.
    pub async fn carry_semantic_vectors(
        &self,
        collection_id: &str,
        index_id: &str,
        fence: Option<&JobFence>,
        signal: Option<&JobSignal>,
    ) -> Result<u64> {
        let dims = self.semantic_dimensions(collection_id, index_id).await?;
        let vectors = if dims == semantic::SEMANTIC_DIMS {
            Vectors::Standard
        } else {
            Vectors::Any
        };
        let tenant = &self.tenant_id;
        let Some(earlier) =
            earlier_vectors(&self.pool, tenant, collection_id, index_id, vectors).await?
        else {
            return Ok(0);
        };
        let versions = (earlier.as_str(), index_id);
        let (mut total, mut after) = (0, String::new());
        loop {
            if let (Some(fence), Some(signal)) = (fence, signal) {
                if signal.stopped().is_some() {
                    return Err(fence.stale());
                }
            }
            let mut tx = self.pool.begin().await.map_err(storage_err)?;
            if let Some(fence) = fence {
                fence.require_tenant(tenant)?;
                if !lock_generation(&mut tx, fence).await? {
                    return Err(fence.stale());
                }
            }
            let (copied, last) =
                copy_vectors(&mut tx, tenant, collection_id, versions, vectors, &after).await?;
            tx.commit().await.map_err(storage_err)?;
            total += copied;
            match last {
                Some(last) => after = last,
                None => return Ok(total),
            }
        }
    }
}
