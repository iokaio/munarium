// SPDX-License-Identifier: Apache-2.0
//! Bounded refusal totals. A failed primary never turns a refusal into
//! another admission. Only a snapshot and the writer's counters survive
//! across awaits. Nothing here owns a connection between checkpoints.
use crate::metrics::{labels, Metrics};
use chrono::{DateTime, Utc};
use munarium_store_pg::audit_refusals::{checkpoint, Bucket, Interval};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) enum Reason {
    Memory,
    Writer,
}

impl Reason {
    fn label(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Writer => "writer",
        }
    }
}

#[derive(Default)]
struct Counters {
    rows: BTreeMap<Bucket, i64>,
    bytes: usize,
    logged: [Option<DateTime<Utc>>; 2],
    gap: Option<Interval>,
    closing: bool,
    dirty: bool,
}

// Leave room for the snapshot, bind buffers, and one tree node per bucket.
pub(super) fn allowance(limit: u64) -> usize {
    usize::try_from(limit / 64).unwrap_or(usize::MAX)
}

fn charge(tenant: &str) -> usize {
    tenant.len().saturating_add(256).saturating_mul(4)
}

pub(crate) struct Refusals {
    generation: uuid::Uuid,
    pool: sqlx::PgPool,
    metrics: Arc<Metrics>,
    budget: usize,
    inner: Mutex<Counters>,
    flush: tokio::sync::Mutex<()>,
}

impl Refusals {
    pub(crate) async fn start(
        workers: &crate::lifecycle::Workers,
        pool: &sqlx::PgPool,
        metrics: Arc<Metrics>,
        limit: u64,
    ) -> Result<Arc<Self>, sqlx::Error> {
        let counts = Arc::new(Self {
            generation: uuid::Uuid::new_v4(),
            pool: pool.clone(),
            metrics,
            budget: allowance(limit),
            inner: Mutex::default(),
            flush: tokio::sync::Mutex::new(()),
        });
        counts.save(false).await?;
        let writer = counts.clone();
        workers.start(async move {
            let mut heartbeat = tokio::time::Instant::now();
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let dirty = writer.inner.lock().unwrap_or_else(|e| e.into_inner()).dirty;
                if (dirty || heartbeat.elapsed() >= Duration::from_secs(30))
                    && writer.save(false).await.is_ok()
                {
                    heartbeat = tokio::time::Instant::now();
                }
            }
        });
        Ok(counts)
    }

    pub(super) fn count(&self, tenant: &str, reason: Reason) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.dirty = true;
        let now = Utc::now();
        let minute =
            DateTime::from_timestamp(now.timestamp().div_euclid(60) * 60, 0).unwrap_or(now);
        let name = reason.label();
        self.metrics
            .inc("munarium_audit_refusals_total", labels(&[("reason", name)]));
        if inner.logged[reason as usize] != Some(minute) {
            inner.logged[reason as usize] = Some(minute);
            tracing::warn!(reason=name,%minute,"audit capacity refused a request before dispatch");
        }
        let cost = charge(tenant);
        if cost <= self.budget {
            let bucket = Bucket {
                tenant: tenant.to_owned(),
                reason: name,
                minute,
            };
            if let Some(count) = inner.rows.get_mut(&bucket) {
                *count = count.saturating_add(1);
                return;
            }
            if cost <= self.budget.saturating_sub(inner.bytes) {
                inner.rows.insert(bucket, 1);
                inner.bytes += cost;
                return;
            }
        }
        // A prolonged outage or very high cardinality can exhaust the
        // counter allowance. Keep the metric and report the interval.
        let start = inner.gap.map_or(now, |g| g.0.min(now));
        inner.gap = Some((start, now));
    }

    pub(super) async fn save(&self, closing: bool) -> Result<(), sqlx::Error> {
        let _flush = self.flush.lock().await;
        let (at, rows, gap) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closing {
                return Ok(());
            }
            inner.closing = closing;
            inner.dirty = false;
            let snapshot = inner
                .rows
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect::<Vec<_>>();
            (Utc::now(), snapshot, inner.gap)
        };
        if let Err(error) = checkpoint(&self.pool, self.generation, at, closing, gap, &rows).await {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).dirty = true;
            return Err(error);
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for (key, n) in rows {
            if key.minute + chrono::Duration::minutes(1) <= at && inner.rows.get(&key) == Some(&n) {
                inner.rows.remove(&key);
                inner.bytes -= charge(&key.tenant);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn refusal_counts_are_cumulative_and_an_unclosed_generation_warns() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let state = crate::AppState::new(cfg).await.unwrap();
    let pool = state.pg_pool().unwrap();
    let writer = &state.interactions_tx.admission.as_ref().unwrap().refusals;
    writer.count("first", Reason::Memory);
    writer.save(false).await.unwrap();
    writer.count("first", Reason::Memory);
    writer.count("second", Reason::Writer);
    writer.save(true).await.unwrap();
    let counts:Vec<(String,String,i64)>=sqlx::query_as("SELECT tenant_id,reason,sum(refused)::bigint FROM audit_refusals WHERE generation=$1 GROUP BY tenant_id,reason ORDER BY tenant_id")
        .bind(writer.generation).fetch_all(pool).await.unwrap();
    assert_eq!(
        counts,
        vec![
            ("first".into(), "memory".into(), 2),
            ("second".into(), "writer".into(), 1)
        ]
    );
    let other = uuid::Uuid::new_v4();
    let old = Utc::now() - chrono::Duration::minutes(4);
    checkpoint(pool, other, old, false, None, &[])
        .await
        .unwrap();
    use munarium_store_pg::audit_refusals::uncertainty;
    let from = old.to_rfc3339();
    let to = Utc::now().to_rfc3339();
    assert_eq!(uncertainty(pool, &from, &to).await.unwrap().gaps.len(), 1);
    checkpoint(pool, other, Utc::now(), true, None, &[])
        .await
        .unwrap();
    assert!(uncertainty(pool, &from, &to).await.unwrap().gaps.is_empty());
}

#[cfg(test)]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn refusal_intervals_overlap_the_page_and_stay_separate() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let state = crate::AppState::new(cfg).await.unwrap();
    let pool = state.pg_pool().unwrap();
    let now = chrono::DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    for n in 0..8 {
        let end = now - chrono::Duration::days(n);
        checkpoint(
            pool,
            uuid::Uuid::new_v4(),
            end,
            true,
            Some((end - chrono::Duration::minutes(10), end)),
            &[],
        )
        .await
        .unwrap();
    }
    let from = (now - chrono::Duration::days(6)).to_rfc3339();
    let to = (now - chrono::Duration::days(1)).to_rfc3339();
    let page = munarium_store_pg::audit_refusals::uncertainty(pool, &from, &to)
        .await
        .unwrap();
    assert_eq!(page.remaining, 1);
    assert_eq!(page.gaps.len(), 5);
    for (i, (start, end)) in page.gaps.into_iter().enumerate() {
        assert_eq!(end, now - chrono::Duration::days(i as i64 + 1));
        assert_eq!(end - start, chrono::Duration::minutes(10));
    }
}
