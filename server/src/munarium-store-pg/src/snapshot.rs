// SPDX-License-Identifier: Apache-2.0
//! The reads of a version: its chain with the head, the facts at that head and
//! the whole point-in-time view. The chain is walked and its policies are
//! checked once for each read, and every part of a view comes from one
//! database snapshot.
use crate::claim_buckets::TABLE_FIRST;
use crate::metered::{self, Meter};
use crate::position::{self, ReplicaReads};
use crate::{locked_anchors, pg_pin, storage_err, unsigned_bigint, visible_claims, PgStore};
use munarium_core::ledger::{resolve_slice, FactQuery};
use munarium_core::promises::status_as_of;
use munarium_core::types::*;
use munarium_core::{KernelError, Result};
use sqlx::{PgExecutor, Row};

/// The chain of a version, root first, and the highest number in it. `claims`
/// are the tables with its claims.
pub(crate) async fn chain_and_head(
    db: impl PgExecutor<'_>,
    tenant_id: &str,
    claims: &str,
    version_id: &str,
) -> Result<(Vec<String>, Seq)> {
    let rows = chain_rows(db, tenant_id, claims, version_id, false)
        .await
        .map_err(storage_err)?;
    let (bounds, head) = checked_chain(rows, version_id)?;
    Ok((bounds.into_iter().map(|(id, _)| id).collect(), head))
}

async fn chain_rows(
    db: impl PgExecutor<'_>,
    tenant_id: &str,
    claims: &str,
    version_id: &str,
    project: bool,
) -> sqlx::Result<Vec<sqlx::postgres::PgRow>> {
    // Each version looks its own highest numbers up at the end of an index.
    let mut sql = format!(
        "WITH RECURSIVE chain AS (
             SELECT id, parent_id, metadata, 0 AS depth
               FROM memory_versions
              WHERE tenant_id = $1 AND id = $2
             UNION ALL
             SELECT v.id, v.parent_id, v.metadata, chain.depth + 1
               FROM memory_versions v
               JOIN chain ON v.id = chain.parent_id AND v.tenant_id = $1
         )
         SELECT id, metadata, GREATEST(
                    COALESCE((SELECT MAX(seq) FROM {claims} AS c
                               WHERE tenant_id = $1 AND version_id = chain.id), 0),
                    COALESCE((SELECT MAX(seq) FROM anchors
                               WHERE tenant_id = $1 AND version_id = chain.id), 0),
                    COALESCE((SELECT MAX(GREATEST(seq, COALESCE(fulfilled_seq, 0))) FROM promises
                               WHERE tenant_id = $1 AND version_id = chain.id), 0),
                    COALESCE((SELECT MAX(seq) FROM mesh_counters
                               WHERE tenant_id = $1 AND version_id = chain.id), 0)
                ) AS head
           FROM chain {TABLE_FIRST} ORDER BY depth DESC"
    );
    if project {
        sql = sql.replace("AS head", &format!("AS head, {}", position::ADMISSION));
    }
    sqlx::query(&sql)
        .bind(tenant_id)
        .bind(version_id)
        .fetch_all(db)
        .await
}

type Bounds = Vec<(String, Seq)>;

fn checked_chain(rows: Vec<sqlx::postgres::PgRow>, version_id: &str) -> Result<(Bounds, Seq)> {
    if rows.is_empty() {
        return Err(KernelError::NotFound {
            kind: "version",
            id: version_id.to_string(),
        });
    }
    let mut chain = Vec::with_capacity(rows.len());
    let mut head = 0;
    for row in rows {
        let metadata: Option<sqlx::types::Json<munarium_core::json::LiteralValue>> =
            row.get("metadata");
        munarium_core::governance::GovernancePolicy::from_stored_metadata(
            metadata.as_ref().map(|m| &m.0 .0),
        )?;
        let last = unsigned_bigint(row.get("head"), "head")?;
        head = last.max(head);
        chain.push((row.get("id"), last));
    }
    Ok((chain, head))
}

fn eligible(q: &FactQuery) -> bool {
    q.scope_prefix.as_ref().is_none_or(|s| !s.contains('\0'))
}

async fn routed_facts(
    store: &PgStore,
    version: &str,
    q: &FactQuery,
    reads: &ReplicaReads,
) -> Result<(Vec<Claim>, Seq)> {
    let tenant = &store.tenant_id;
    let claims = store.place(version).await?.source();
    // Borrow only for admission. A replay wait holds no primary connection.
    let project = reads.enabled();
    let rows = match chain_rows(&store.pool, tenant, &claims, version, project).await {
        Err(e) if project && position::proof_unavailable(&e) => {
            reads.disable();
            chain_rows(&store.pool, tenant, &claims, version, false)
                .await
                .map_err(storage_err)?
        }
        result => result.map_err(storage_err)?,
    };
    let position = rows
        .first()
        .filter(|_| reads.enabled())
        .and_then(|row| reads.position(row));
    let (bounds, head) = checked_chain(rows, version)?;
    if let Some(facts) = reads
        .fetch_facts(
            position.as_ref(),
            tenant,
            &claims,
            &bounds,
            q,
            store.meter(),
        )
        .await
    {
        return Ok((facts?, head));
    }
    // Never decide again. Even a later correction on a parent below the
    // leaf's head must stay outside the admitted view.
    let mut db = store.pool.acquire().await.map_err(storage_err)?;
    let facts = crate::primary_claims(&mut db, tenant, &claims, &bounds, q, store.meter()).await?;
    Ok((facts, head))
}

/// The facts as they are at the head that is returned with them. A claim
/// appended between the two statements has a higher number and stays out.
pub(crate) async fn facts_and_head(
    store: &PgStore,
    version_id: &str,
    q: &FactQuery,
) -> Result<(Vec<Claim>, Seq)> {
    if let Some(reads) = store.replicas.as_ref().filter(|_| eligible(q)) {
        return routed_facts(store, version_id, q, reads).await;
    }
    let claims = store.place(version_id).await?.source();
    let mut db = store.pool.acquire().await.map_err(storage_err)?;
    let (chain, head) = chain_and_head(&mut *db, &store.tenant_id, &claims, version_id).await?;
    let q = FactQuery {
        as_of_seq: Some(q.as_of_seq.map_or(head, |pin| pin.min(head))),
        ..q.clone()
    };
    let facts = visible_claims(
        &mut db,
        &store.tenant_id,
        &claims,
        &chain,
        &q,
        store.meter(),
    )
    .await?;
    Ok((facts, head))
}

/// The view of `munarium_core::storage::load_snapshot`.
pub(crate) async fn read(
    store: &PgStore,
    version_id: &str,
    scope_prefix: Option<&str>,
    fact_limit: Option<usize>,
    as_of_seq: Option<Seq>,
) -> Result<MeshSnapshot> {
    let (tenant_id, meter) = (&store.tenant_id, store.meter());
    let claims = store.place(version_id).await?.source();
    let mut tx = store
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(storage_err)?;
    let (chain, _) = chain_and_head(&mut *tx, tenant_id, &claims, version_id).await?;
    let asked = FactQuery {
        scope_prefix: scope_prefix.map(String::from),
        as_of_seq,
        statuses: Vec::new(),
        limit: fact_limit,
    };
    // Stored digests have no history, so a pinned view builds its own.
    let stored = match as_of_seq {
        Some(_) => Vec::new(),
        None => digests(&mut *tx, tenant_id, &chain, meter).await?,
    };
    let (facts, digests) = if stored.is_empty() {
        let every = FactQuery {
            as_of_seq,
            ..Default::default()
        };
        let all = visible_claims(&mut tx, tenant_id, &claims, &chain, &every, meter).await?;
        let built = munarium_core::digests::build_ladder(version_id, &all);
        metered::count(meter, &built)?;
        let facts = metered::narrow(meter, all, |all| resolve_slice(all, &asked));
        (facts, built)
    } else {
        let facts = visible_claims(&mut tx, tenant_id, &claims, &chain, &asked, meter).await?;
        (facts, stored)
    };
    let snapshot = MeshSnapshot {
        version_id: version_id.to_string(),
        facts,
        anchors: locked_anchors(&mut *tx, tenant_id, &chain, as_of_seq, None, meter).await?,
        digests,
        promises: promises(&mut *tx, tenant_id, &chain, as_of_seq, meter).await?,
        counters: counter_totals(&mut *tx, tenant_id, &chain, as_of_seq, meter).await?,
        entities: Vec::new(),
        as_of_seq,
        as_of_date: None,
    };
    tx.commit().await.map_err(storage_err)?;
    Ok(snapshot)
}

pub(crate) async fn promises(
    db: impl PgExecutor<'_>,
    tenant_id: &str,
    chain: &[String],
    as_of_seq: Option<Seq>,
    meter: Meter<'_>,
) -> Result<Vec<Promise>> {
    let query = sqlx::query(
        "SELECT * FROM promises WHERE tenant_id = $1 AND version_id = ANY($2)
              ORDER BY seq, key",
    )
    .bind(tenant_id)
    .bind(chain);
    let promises = metered::rows(db, query, meter, |r| {
        let seq = unsigned_bigint(r.get("seq"), "seq")?;
        if let Some(pin) = as_of_seq {
            if seq > pin {
                return Ok(None); // post-pin registration hidden
            }
        }
        let status = match r.get::<String, _>("status").as_str() {
            "fulfilled" => PromiseStatus::Fulfilled,
            "expired" => PromiseStatus::Expired,
            "violated" => PromiseStatus::Violated,
            _ => PromiseStatus::Open,
        };
        let mut p = Promise {
            id: r.get("id"),
            version_id: r.get("version_id"),
            key: r.get("key"),
            kind: r.get("kind"),
            description: r.get("description"),
            origin_scope: r.get("origin_scope"),
            due_scope: r.get("due_scope"),
            status,
            seq,
            fulfilled_seq: r
                .get::<Option<i64>, _>("fulfilled_seq")
                .map(|s| unsigned_bigint(s, "fulfilled_seq"))
                .transpose()?,
        };
        p.status = status_as_of(&p, as_of_seq); // post-pin fulfillment reads open
        if p.status == PromiseStatus::Open {
            p.fulfilled_seq = None;
        }
        Ok(Some(p))
    });
    Ok(promises.await?)
}

pub(crate) async fn counter_totals(
    db: impl PgExecutor<'_>,
    tenant_id: &str,
    chain: &[String],
    as_of_seq: Option<Seq>,
    meter: Meter<'_>,
) -> Result<Vec<CounterTotal>> {
    let query = sqlx::query(
        "SELECT key, SUM(count)::BIGINT AS total, MAX(budget) AS budget
               FROM mesh_counters
              WHERE tenant_id = $1 AND version_id = ANY($2)
                AND ($3::bigint IS NULL OR seq <= $3)
              GROUP BY key ORDER BY key",
    )
    .bind(tenant_id)
    .bind(chain)
    .bind(pg_pin(as_of_seq));
    let totals = metered::rows(db, query, meter, |r| {
        Ok(Some(CounterTotal {
            key: r.get("key"),
            total: unsigned_bigint(r.get("total"), "total")?,
            budget: r
                .get::<Option<i64>, _>("budget")
                .map(|b| unsigned_bigint(b, "budget"))
                .transpose()?,
        }))
    });
    Ok(totals.await?)
}

pub(crate) async fn digests(
    db: impl PgExecutor<'_>,
    tenant_id: &str,
    chain: &[String],
    meter: Meter<'_>,
) -> Result<Vec<Digest>> {
    let query = sqlx::query(
        "SELECT * FROM digests WHERE tenant_id = $1 AND version_id = ANY($2)
              ORDER BY version_id, tier, scope_path",
    )
    .bind(tenant_id)
    .bind(chain);
    let digests = metered::rows(db, query, meter, |r| {
        Ok(Some(Digest {
            version_id: r.get("version_id"),
            tier: r.get::<i16, _>("tier") as u8,
            scope_path: r.get("scope_path"),
            content: r.get("content"),
            content_hash: r.get("content_hash"),
            built_from_seq: unsigned_bigint(r.get("built_from_seq"), "built_from_seq")?,
        }))
    });
    Ok(digests.await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_core::storage::{load_snapshot, NewClaim, StorageBackend};

    /// A view and a fact read return what separate reads of their parts
    /// return, at every pin, and both refuse a version of another tenant.
    #[tokio::test]
    async fn a_view_holds_what_its_parts_hold() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return;
        };
        let tenant = format!("view-{}", uuid::Uuid::new_v4().simple());
        let store = PgStore::connect(&url, &tenant).await.unwrap();
        let root = store.create_version(None, None).await.unwrap();
        let scoped = |key: &str, value: &str, scope: &str| {
            let mut claim = NewClaim::fact("hero", key, value);
            claim.scope_path = Some(scope.into());
            claim
        };
        let eyes = store
            .append_claim(&root, scoped("eyes", "green", "ch1"), None)
            .await
            .unwrap();
        store
            .append_claim(&root, scoped("home", "Oslo", "ch2"), None)
            .await
            .unwrap();
        store
            .register_promise(&root, "letter", "setup", "open it", None, Some("ch3"))
            .await
            .unwrap();
        store
            .lock_anchor(&root, "hero", "name", "Ansel", None, None)
            .await
            .unwrap();
        let leaf = store.create_version(Some(&root), None).await.unwrap();
        let mut corrected = scoped("eyes", "blue", "ch1.s1");
        corrected.claim_type = ClaimType::Correction;
        corrected.supersedes_id = Some(eyes.id);
        store.append_claim(&leaf, corrected, None).await.unwrap();
        store
            .record_counts(&leaf, "words", "ch1", 7, Some(9))
            .await
            .unwrap();
        store.fulfill_promise(&leaf, "letter").await.unwrap();
        store
            .append_claim(&leaf, scoped("home", "Rome", "ch1"), None)
            .await
            .unwrap();
        let head = store.head(&leaf).await.unwrap();
        assert!(head >= 4);

        for stored in [false, true] {
            if stored {
                let digest = Digest {
                    version_id: leaf.clone(),
                    tier: 1,
                    scope_path: "ch1".into(),
                    content: "stored".into(),
                    content_hash: "hash".into(),
                    built_from_seq: head,
                };
                store.upsert_digest(&digest).await.unwrap();
            }
            for pin in std::iter::once(None).chain((0..=head + 1).map(Some)) {
                for (scope, limit) in [(None, None), (Some("ch1"), None), (Some("ch1"), Some(1))] {
                    let query = FactQuery {
                        scope_prefix: scope.map(String::from),
                        as_of_seq: pin,
                        statuses: Vec::new(),
                        limit,
                    };
                    let facts = store.slice_facts(&leaf, &query).await.unwrap();
                    let digests = if pin.is_none() && stored {
                        store.digests(&leaf).await.unwrap()
                    } else {
                        let every = FactQuery {
                            as_of_seq: pin,
                            ..Default::default()
                        };
                        let all = store.slice_facts(&leaf, &every).await.unwrap();
                        munarium_core::digests::build_ladder(&leaf, &all)
                    };
                    let parts = MeshSnapshot {
                        version_id: leaf.clone(),
                        facts: facts.clone(),
                        anchors: store.anchors(&leaf, pin).await.unwrap(),
                        digests,
                        promises: store.promises(&leaf, pin).await.unwrap(),
                        counters: store.counter_totals(&leaf, pin).await.unwrap(),
                        entities: Vec::new(),
                        as_of_seq: pin,
                        as_of_date: None,
                    };
                    let view = load_snapshot(&store, &leaf, scope, limit, pin)
                        .await
                        .unwrap();
                    assert_eq!(format!("{view:?}"), format!("{parts:?}"));
                    let read = store.facts_and_head(&leaf, &query).await.unwrap();
                    assert_eq!(format!("{read:?}"), format!("{:?}", (facts, head)));
                }
            }
        }

        let other = store.with_tenant(&format!("{tenant}-other"));
        for refused in [
            load_snapshot(&other, &leaf, None, None, None).await.err(),
            other
                .facts_and_head(&leaf, &FactQuery::default())
                .await
                .err(),
            other.head(&leaf).await.err(),
        ] {
            assert!(matches!(
                refused,
                Some(KernelError::NotFound {
                    kind: "version",
                    ..
                })
            ));
        }
    }

    #[test]
    fn standby_fact_eligibility() {
        let mut q = FactQuery::default();
        assert!(eligible(&q));
        q.scope_prefix = Some("part".into());
        assert!(eligible(&q));
        q.limit = Some(1);
        assert!(eligible(&q));
        q.scope_prefix = Some("part\0".into());
        assert!(!eligible(&q));
    }

    #[tokio::test]
    #[ignore = "requires isolated primary and physical standby with SELECT on claims"]
    async fn standby_facts_after_correction() {
        let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap();
        let reader = std::env::var("MUNARIUM_TEST_REPLICA_URL").unwrap();
        let reads = ReplicaReads::new(&reader, "replica_ops.receiver", 1);
        let tenant = format!("facts-{}", uuid::Uuid::new_v4().simple());
        let store = PgStore::connect_with_replica(&url, &tenant, 3, Some(&reads))
            .await
            .unwrap();
        assert_eq!(
            crate::claim_values::prepare(store.pool(), None)
                .await
                .unwrap(),
            crate::claim_values::Check::Done
        );
        let root = store.create_version(None, None).await.unwrap();
        let first = store
            .append_claim(&root, NewClaim::fact("hero", "home", "Oslo"), None)
            .await
            .unwrap();
        let leaf = store.create_version(Some(&root), None).await.unwrap();
        let mut edit = NewClaim::fact("hero", "home", "Rome");
        edit.claim_type = ClaimType::Correction;
        edit.supersedes_id = Some(first.id);
        let last = store.append_claim(&leaf, edit, None).await.unwrap();
        let mut query = FactQuery {
            limit: Some(1),
            ..Default::default()
        };
        let check = async |q: &FactQuery, city: &str| {
            let (facts, head) = store
                .with_tenant(&tenant)
                .facts_and_head(&leaf, q)
                .await
                .unwrap();
            assert_eq!(head, last.seq);
            assert_eq!(facts.len(), 1);
            assert_eq!(facts[0].value, city);
        };
        check(&query, "Rome").await;
        query.as_of_seq = Some(first.seq);
        check(&query, "Oslo").await;
        assert!(matches!(
            store
                .with_tenant("other")
                .facts_and_head(&leaf, &query)
                .await,
            Err(KernelError::NotFound { .. })
        ));
        let count = |name: &str| reads.counters().find(|(k, _)| *k == name).unwrap().1;
        // A lagging first attempt may correctly use the primary. Require
        // a real standby answer once this isolated follower has caught up.
        for limit in [Some(1), None] {
            query.limit = limit;
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let before = count("fact_read");
                    check(&query, "Oslo").await;
                    if count("fact_read") > before {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            })
            .await
            .unwrap();
        }
        // A refused standby read is the answer, without a second read.
        struct Full;
        impl metered::RowMeter for Full {
            fn take(&self, _: usize) -> bool {
                false
            }
            fn give_back(&self, _: usize) {}
        }
        let before: Vec<_> = reads.counters().collect();
        let full = store.clone().with_meter(std::sync::Arc::new(Full));
        assert!(matches!(
            full.facts_and_head(&leaf, &query).await,
            Err(KernelError::Overloaded(_))
        ));
        assert_eq!(reads.counters().collect::<Vec<_>>(), before);
        check(&query, "Oslo").await;
        query.as_of_seq = None;
        check(&query, "Rome").await;
        reads.disable();
        query.as_of_seq = Some(first.seq);
        let before = count("fact_fallback_disabled");
        check(&query, "Oslo").await;
        assert_eq!(count("fact_fallback_disabled"), before + 1);
    }
}
