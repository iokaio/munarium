// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::answers_api::{AnswerSource, SourceReference};
use munarium_core::hierarchy::EvidenceBlock;
use std::collections::{BTreeSet, HashMap};

#[derive(Serialize, Deserialize, sqlx::FromRow)]
pub(super) struct Passage {
    pub collection_id: String,
    index_version: String,
    pub source_id: String,
    source_path: String,
    source_hash: String,
    chunk_id: String,
    body: String,
}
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
                let extra = sqlx::query_as::<_, Passage>(
                    "SELECT k.collection_id,$3::text AS index_version,k.source_id,
                    s.filename AS source_path,k.source_hash,k.chunk_id,k.text AS body
                    FROM collection_chunks k JOIN sources s USING(tenant_id,source_id)
                    WHERE k.tenant_id=$1 AND k.collection_id=$2 AND k.chunk_id=ANY($4)
                      AND k.index_version_id=ANY(ARRAY[$3,(SELECT passage_base($1,$3))])
                      AND (k.index_version_id=$3 OR NOT EXISTS (
                          SELECT FROM index_version_replaced r
                           WHERE r.tenant_id=$1 AND r.index_version_id=$3 AND r.source_id=k.source_id))
                    ORDER BY k.chunk_id",
                )
                .persistent(munarium_store_pg::session::named())
                .bind(tenant)
                .bind(collection)
                .bind(&e.index_version)
                .bind(&missing)
                .fetch_all(&mut **tx)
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
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM collections WHERE tenant_id=$1
            AND id=ANY($2) AND status='active' AND access_level<=$3
            AND ($4 OR compartments <@ $5::text[])",
        )
        .bind(&a.tenant_id)
        .bind(&self.collections)
        .bind(a.level)
        .bind(a.all_compartments)
        .bind(&a.compartments)
        .fetch_one(&mut **tx)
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
        // Include row versions to detect a change followed by a restoration.
        let policies:Vec<(Value,Option<Value>)>=sqlx::query_as(
            "SELECT jsonb_build_array(c.id,c.xmin::text,c.shape_ref,c.access_level,c.compartments,
                a.xmin::text, g.revision, b.revision, v.revision, i.id, i.xmin::text),g.policy
             FROM collections c JOIN certified_answer_settings a ON a.tenant_id=c.tenant_id AND a.collection_id=c.id AND a.enabled
             LEFT JOIN LATERAL (SELECT revision,policy FROM collection_governance
                WHERE tenant_id=c.tenant_id AND collection_id=c.id ORDER BY revision DESC LIMIT 1) g ON true
             LEFT JOIN collection_inference_bindings b ON b.tenant_id=c.tenant_id AND b.collection_id=c.id
             LEFT JOIN collection_vocabularies v ON v.tenant_id=c.tenant_id AND v.collection_id=c.id
             LEFT JOIN index_versions i ON i.tenant_id=c.tenant_id AND i.collection_id=c.id AND i.active
             WHERE c.tenant_id=$1 AND c.id=ANY($2) AND c.status='active'
                AND NOT collection_retention_denied($1,c.id,i.manifest->'retention_exclusions')
             ORDER BY c.id FOR SHARE OF c,a")
            .bind(tenant).bind(&self.collections).fetch_all(&mut **tx).await.map_err(database)?;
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
        let passages = lock_passages(tx, tenant, &pins.passages).await?;
        if passages.len() != pins.passages.len() {
            return Ok(None);
        }
        let mut claims = Vec::new();
        for pin in &pins.claims {
            let stamp:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_array(c.xmin::text,m.xmin::text,h.current_seq)
                FROM claims c JOIN memory_versions m ON (m.tenant_id,m.id)=(c.tenant_id,c.version_id)
                JOIN lineage_heads h ON (h.tenant_id,h.lineage_root_id)=(m.tenant_id,m.lineage_root_id)
                WHERE c.tenant_id=$1 AND c.id=$2 AND c.version_id=$3 AND c.seq=$4 AND c.status='accepted'
                 AND NOT EXISTS(SELECT FROM claims d WHERE d.tenant_id=$1 AND d.version_id=c.version_id
                     AND d.subject=c.subject AND d.key=c.key AND d.status='disputed'
                     AND NOT EXISTS(SELECT FROM claims next WHERE next.tenant_id=$1 AND next.supersedes_id=d.id))
                 AND m.status='active' AND NOT EXISTS (SELECT FROM claims s WHERE s.tenant_id=$1 AND s.supersedes_id=c.id)
                 FOR SHARE OF c,m,h")
                .bind(tenant).bind(&pin.id).bind(&pin.version).bind(pin.seq as i64)
                .fetch_optional(&mut **tx).await.map_err(database)?;
            let Some(stamp) = stamp else { return Ok(None) };
            claims.push(stamp);
        }
        let mut parent = None;
        if let Some(session) = &self.session_id {
            parent=sqlx::query_scalar::<_,Value>("SELECT jsonb_build_array(t.xmin::text,r.xmin::text)
                FROM sessions s JOIN session_turns t ON (t.tenant_id,t.session_id,t.uid)=(s.tenant_id,s.id,s.uid)
                JOIN runbooks r ON (r.tenant_id,r.runbook_ref)=(s.tenant_id,s.runbook_ref)
                WHERE s.tenant_id=$1 AND s.id=$2 AND s.uid=$3 AND s.runbook_ref=$4 AND t.ordinal=1
                AND r.status='active' AND s.state<>'expired' AND (s.state<>'open' OR $5::float8=0 OR
                    COALESCE(s.last_turn_at,s.created_at)>=clock_timestamp()-make_interval(secs=>$5))
                FOR SHARE OF s,t,r")
                .bind(tenant).bind(session).bind(&self.author).bind(&self.runbook_ref)
                .bind(state.config.session_idle_ttl_secs as f64).fetch_optional(&mut **tx).await.map_err(database)?;
            if parent.is_none() {
                return Ok(None);
            }
        }
        Ok(Some(json!([revisions, passages, claims, parent])))
    }
}

async fn lock_passages(tx: &mut Tx<'_>, tenant: &str, passages: &[Passage]) -> Result<Vec<Value>> {
    if passages.is_empty() {
        return Ok(Vec::new());
    }
    // The join to a JSON recordset alone cannot prune partitions at plan time.
    // Pass the same keys separately and plan with the values on every call.
    let keys: BTreeSet<_> = passages.iter().map(|p| p.collection_id.as_str()).collect();
    sqlx::query_scalar(include_str!("passages.sql"))
        .persistent(munarium_store_pg::session::named())
        .bind(tenant)
        .bind(json!(passages))
        .bind(keys.into_iter().collect::<Vec<_>>())
        .fetch_all(&mut **tx)
        .await
        .map_err(database)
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
        let stamps = lock_passages(&mut tx, tenant, &pins).await.unwrap();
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
