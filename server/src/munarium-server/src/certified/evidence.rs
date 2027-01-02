// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::answers_api::{AnswerSource, SourceReference};
use munarium_core::hierarchy::EvidenceBlock;
use std::collections::{BTreeSet, HashMap};
use store::Passage;

#[derive(Serialize, Deserialize)]
pub(super) struct ClaimPin {
    pub id: String,
    version: String,
    seq: u64,
}

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct Pins {
    pub(super) passages: Vec<Passage>,
    pub(super) claims: Vec<ClaimPin>,
    sent: usize,
    #[serde(skip)]
    envelopes: Vec<dto::CollectionEnvelopeDto>,
    #[serde(default)]
    support: Option<dto::StatementSupportDto>,
}

impl Pins {
    // Envelopes are produced before cross-collection merging. Each source
    // vector is sorted and deduplicated separately. Never zip the vectors.
    pub(super) async fn resolve_envelopes(
        &mut self,
        tx: &mut Tx<'_>,
        tenant: &str,
        question: &Question,
    ) -> Result<bool> {
        for item in std::mem::take(&mut self.envelopes) {
            let Some(collection) = question.collections.get(&item.collection) else {
                return Ok(false);
            };
            let e = item.envelope;
            let mut chunks = BTreeSet::new();
            let mut sources = BTreeSet::new();
            let mut paths = BTreeSet::new();
            let mut hashes = BTreeSet::new();
            for p in &self.passages {
                if p.collection_id == *collection && p.index_version == e.index_version {
                    chunks.insert(p.chunk_id.clone());
                    sources.insert(p.source_id.clone());
                    paths.insert(p.source_path.clone());
                    hashes.insert(p.source_hash.clone());
                }
            }
            let wanted = e.chunk_ids.into_iter().collect::<BTreeSet<_>>();
            let missing = wanted.difference(&chunks).cloned().collect::<Vec<_>>();
            if !missing.is_empty() {
                let extra =
                    store::passages(&mut **tx, tenant, collection, &e.index_version, &missing)
                        .await
                        .map_err(database)?;
                for p in extra {
                    chunks.insert(p.chunk_id.clone());
                    sources.insert(p.source_id.clone());
                    paths.insert(p.source_path.clone());
                    hashes.insert(p.source_hash.clone());
                    self.passages.push(p);
                }
            }
            if chunks != wanted
                || sources != e.source_ids.into_iter().collect()
                || paths != e.source_paths.into_iter().collect()
                || hashes != e.source_content_hashes.into_iter().collect()
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn query(
        sources: &[AnswerSource],
        references: &HashMap<String, SourceReference>,
        sent: usize,
    ) -> Option<Self> {
        if sent == 0 || sent > sources.len() {
            return None;
        }
        let mut pins = Self {
            sent,
            ..Default::default()
        };
        for source in &sources[..sent] {
            let reference = references.get(&source.id)?;
            pins.passages.push(Passage {
                collection_id: source.collection.clone(),
                index_version: source.index_version.clone(),
                source_id: source.source_id.clone(),
                source_path: source.source_path.clone(),
                source_hash: source.source_content_hash.clone(),
                chunk_id: reference.chunk_id.clone(),
                body: source.text.clone(),
            });
        }
        Some(pins)
    }

    pub(crate) fn turn(
        q: &Question,
        turn: &dto::TurnResponse,
        blocks: Option<&[(String, EvidenceBlock)]>,
        context: Option<&str>,
    ) -> Option<Self> {
        let completion = turn.completion.as_ref()?;
        let sent = completion.model_context.as_ref()?.passages_sent as usize;
        if sent == 0
            || completion.text.trim().is_empty()
            || !turn.skipped.is_empty()
            || completion
                .verification
                .as_ref()
                .is_some_and(|v| !v.violations.is_empty())
            || completion
                .statement_support
                .as_ref()
                .is_some_and(|s| s.refused || s.unsupported != 0 || s.not_checked != 0)
            || completion
                .multi_collection
                .as_ref()
                .is_some_and(|m| m.partial || m.unverified != 0)
        {
            return None;
        }
        let mut pins = Self {
            sent,
            support: completion.statement_support.clone(),
            envelopes: turn.envelopes.clone(),
            ..Default::default()
        };
        if let Some(blocks) = blocks {
            let lines = context?
                .lines()
                .map(serde_json::from_str::<Value>)
                .collect::<std::result::Result<Vec<_>, _>>()
                .ok()?;
            if lines.len() != sent {
                return None;
            }
            let mut expected = 0;
            for (layer, block) in blocks {
                match block {
                    EvidenceBlock::DocumentHits { hits } => expected += hits.len(),
                    EvidenceBlock::FactSlice { claims, .. } => {
                        let sections = claims
                            .iter()
                            .map(|c| (c.claim_key(), &c.value))
                            .collect::<Vec<_>>();
                        if claims.is_empty()
                            || !lines.iter().any(|l| {
                                l["source_role"] == "ledger_context"
                                    && l["layer"] == *layer
                                    && l["content"]["sections"] == json!(sections)
                            })
                        {
                            return None;
                        }
                        for c in claims {
                            if c.origin.is_some() || c.evidence.is_some() {
                                return None;
                            }
                            pins.claims.push(ClaimPin {
                                id: c.id.clone(),
                                version: c.version_id.clone(),
                                seq: c.seq,
                            });
                        }
                        expected += 1;
                    }
                    EvidenceBlock::CompleteTable(_)
                    | EvidenceBlock::Count(_)
                    | EvidenceBlock::Refusal(_) => return None,
                }
            }
            if expected != sent
                || lines
                    .iter()
                    .filter(|l| l["source_role"] == "document_hit")
                    .any(|l| {
                        !turn.hits.iter().any(|h| {
                            l["citation_id"] == format!("{}/{}", h.collection, h.chunk_id)
                                && l["content"]["text"] == h.text
                        })
                    })
            {
                return None;
            }
        } else if sent > turn.hits.len() {
            return None;
        }
        for hit in &turn.hits {
            let e = &turn
                .envelopes
                .iter()
                .find(|e| e.collection == hit.collection)?
                .envelope;
            pins.passages.push(Passage {
                collection_id: q.collections.get(&hit.collection)?.clone(),
                index_version: e.index_version.clone(),
                source_id: hit.source_id.clone(),
                source_path: hit.source_path.clone(),
                source_hash: hit.source_content_hash.clone(),
                chunk_id: hit.chunk_id.clone(),
                body: hit.text.clone(),
            });
        }
        Some(pins)
    }
}

impl Record {
    pub(super) async fn visible(&self, tx: &mut Tx<'_>, a: &AccessCtx) -> Result<bool> {
        if (!self.claim_ids.is_empty() && !a.all_compartments)
            || self
                .runbook_ref
                .as_ref()
                .is_some_and(|r| !a.permits_runbook(r.split('@').next().unwrap_or_default()))
        {
            return Ok(false);
        }
        let count =
            store::visible_collections(&mut **tx, &a.tenant_id, &self.collections, &reader(a))
                .await
                .map_err(database)?;
        Ok(count as usize == self.collections.len())
    }

    pub(super) async fn snapshot(
        &self,
        tx: &mut Tx<'_>,
        state: &AppState,
        tenant: &str,
        pins: &Pins,
    ) -> Result<Option<Value>> {
        if pins
            .support
            .as_ref()
            .is_some_and(|s| !crate::statement_support::current(state, s))
        {
            return Ok(None);
        }
        let policies = store::lock_collections(&mut **tx, tenant, &self.collections)
            .await
            .map_err(database)?;
        if policies.len() != self.collections.len() {
            return Ok(None);
        }
        let mut revisions = Vec::new();
        for (stamp, policy) in policies {
            let mut publications = Vec::new();
            if self.session_id.is_none() {
                if let Some(value) = policy {
                    let governance: crate::governance_api::CollectionGovernance =
                        serde_json::from_value(value).map_err(|_| storage())?;
                    let Some(now) =
                        crate::governance_api::governing(&governance, Utc::now().date_naive())?
                    else {
                        return Ok(None);
                    };
                    publications = now.into_iter().map(|p| p.id.clone()).collect();
                    publications.sort();
                }
            }
            revisions.push((stamp, publications));
        }
        let passages = store::lock_passages(&mut **tx, tenant, &pins.passages)
            .await
            .map_err(database)?;
        if passages.len() != pins.passages.len() {
            return Ok(None);
        }
        let mut claims = Vec::new();
        for pin in &pins.claims {
            let stamp = store::lock_claim(&mut **tx, tenant, &pin.id, &pin.version, pin.seq as i64)
                .await
                .map_err(database)?;
            let Some(stamp) = stamp else { return Ok(None) };
            claims.push(stamp);
        }
        let mut parent = None;
        if let Some(session) = &self.session_id {
            parent = store::lock_turn(
                &mut **tx,
                tenant,
                session,
                &self.author,
                self.runbook_ref.as_deref(),
                state.config.session_idle_ttl_secs as f64,
            )
            .await
            .map_err(database)?;
            if parent.is_none() {
                return Ok(None);
            }
        }
        Ok(Some(json!([revisions, passages, claims, parent])))
    }
}

#[cfg(test)]
#[tokio::test]
async fn certified_passage_locks_cover_only_the_two_pinned_collections() {
    let Some((_db, config)) = crate::datastore_jobs::drain_tests::isolated_postgres().await else {
        return;
    };
    let state = AppState::new(config).await.unwrap();
    let pool = state.pg_pool().unwrap();
    let tenant = "passage-locks";
    let retrieval = state.retrieval_for(tenant).unwrap();
    let (source, _, _) = retrieval
        .put_source("", "text/plain", "manual.txt", None, b"One passage.")
        .await
        .unwrap();
    let mut expected = Vec::new();
    let mut pins = Vec::new();
    for name in ["left", "right", "other", "unused"] {
        let id = retrieval
            .ensure_collection(name, "text@1", 0, &[], None)
            .await
            .unwrap()
            .id;
        if name == "other" || name == "unused" {
            continue;
        }
        retrieval.bind_source(&id, &source, None).await.unwrap();
        retrieval
            .build_collection_index(&id, 500, 1, true)
            .await
            .unwrap();
        let pin: Passage = sqlx::query_as(
            "SELECT collection_id,index_version_id AS index_version,source_id,
                    'manual.txt' AS source_path,source_hash,chunk_id,text AS body
             FROM collection_chunks WHERE tenant_id=$1 AND collection_id=$2",
        )
        .persistent(munarium_store_pg::session::named())
        .bind(tenant)
        .bind(&id)
        .fetch_one(pool)
        .await
        .unwrap();
        pins.push(pin);
        let leaf: i64 = sqlx::query_scalar(
            "SELECT tableoid::bigint FROM collection_chunks WHERE tenant_id=$1 AND collection_id=$2"
        ).persistent(munarium_store_pg::session::named()).bind(tenant).bind(&id).fetch_one(pool).await.unwrap();
        expected.push(leaf);
    }
    expected.sort_unstable();
    let mut conn = pool.acquire().await.unwrap();
    for _ in 0..7 {
        use sqlx::Connection;
        let mut tx = conn.begin().await.unwrap();
        let stamps = store::lock_passages(&mut *tx, tenant, &pins).await.unwrap();
        assert_eq!(stamps.len(), 2);
        let locked: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT relation::bigint FROM pg_locks JOIN pg_inherits ON inhrelid=relation
             WHERE pid=pg_backend_pid() AND granted AND inhparent='collection_chunks'::regclass
             ORDER BY 1",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert_eq!(locked, expected);
        tx.rollback().await.unwrap();
    }
}
