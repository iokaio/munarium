// SPDX-License-Identifier: Apache-2.0
//! Reads that count their rows while they arrive. The caller can refuse a
//! large result before the rest of it is in memory.
use crate::FactError;
use munarium_core::storage::StoredFinding;
use munarium_core::types::{Anchor, Claim, CounterTotal, Digest, Promise};
use munarium_core::Result;
use serde_json::Value;
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::{query::Query, PgExecutor, Postgres};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use tokio_stream::StreamExt;

/// Counts the memory of the rows of one read.
pub trait RowMeter: Send + Sync {
    /// Room for `bytes` more. `false` ends the read, and the caller knows why.
    fn take(&self, bytes: usize) -> bool;
    /// Rows of this size were dropped again.
    fn give_back(&self, bytes: usize);
}

pub(crate) type Meter<'a> = Option<&'a dyn RowMeter>;

/// The rows of one statement in their order. Each is counted before the next
/// arrives. `decode` leaves a row out with `None`.
pub(crate) async fn rows<T: Held>(
    db: impl PgExecutor<'_>,
    query: Query<'_, Postgres, PgArguments>,
    meter: Meter<'_>,
    mut decode: impl FnMut(&PgRow) -> Result<Option<T>>,
) -> std::result::Result<Vec<T>, FactError> {
    let mut arriving = query.fetch(db);
    let mut out = Vec::new();
    while let Some(row) = arriving.try_next().await.map_err(FactError::Driver)? {
        if let Some(value) = decode(&row).map_err(FactError::Decode)? {
            count(meter, std::slice::from_ref(&value))?;
            out.push(value);
        }
    }
    Ok(out)
}

/// Counts values that were made from rows and are kept beside them.
pub(crate) fn count<T: Held>(meter: Meter<'_>, values: &[T]) -> std::result::Result<(), FactError> {
    match meter {
        Some(meter) if !meter.take(size(values)) => Err(FactError::Refused),
        _ => Ok(()),
    }
}

/// Gives back a counted value that is no longer kept.
pub(crate) fn dropped<T: Held>(meter: Meter<'_>, value: T) {
    if let Some(meter) = meter {
        meter.give_back(size(&[value]));
    }
}

/// Applies `keep` and gives back what it drops.
pub(crate) fn narrow<T: Held>(
    meter: Meter<'_>,
    rows: Vec<T>,
    keep: impl FnOnce(Vec<T>) -> Vec<T>,
) -> Vec<T> {
    let Some(meter) = meter else {
        return keep(rows);
    };
    let before = size(&rows);
    let mut kept = keep(rows);
    kept.shrink_to_fit();
    meter.give_back(before.saturating_sub(size(&kept)));
    kept
}

/// What an attempt has counted. It gives that back when it ends, unless its
/// rows are kept, so that another attempt does not count them twice.
pub(crate) struct Attempt<'a> {
    meter: &'a dyn RowMeter,
    taken: AtomicUsize,
}

impl<'a> Attempt<'a> {
    pub(crate) fn new(meter: &'a dyn RowMeter) -> Self {
        Self {
            meter,
            taken: AtomicUsize::new(0),
        }
    }

    pub(crate) fn keep(&self) {
        self.taken.store(0, Relaxed);
    }
}

impl RowMeter for Attempt<'_> {
    fn take(&self, bytes: usize) -> bool {
        let room = self.meter.take(bytes);
        if room {
            self.taken.fetch_add(bytes, Relaxed);
        }
        room
    }

    fn give_back(&self, bytes: usize) {
        self.taken.fetch_sub(bytes, Relaxed);
        self.meter.give_back(bytes);
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let taken = *self.taken.get_mut();
        if taken > 0 {
            self.meter.give_back(taken);
        }
    }
}

/// An upper limit for what a row takes outside its own fields.
pub(crate) trait Held {
    fn held(&self) -> usize;
}

/// While a vector grows, the old block and the new one of twice its size are
/// there together.
fn size<T: Held>(values: &[T]) -> usize {
    let fields = 3 * std::mem::size_of::<T>();
    values.iter().map(|value| fields + value.held()).sum()
}

/// The allocator rounds each block up.
fn text(value: &str) -> usize {
    value.len() + 16
}

fn some(value: &Option<String>) -> usize {
    value.as_deref().map_or(0, text)
}

fn json(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) => 0,
        // With arbitrary precision a number keeps its digits.
        Value::Number(number) => text(&number.to_string()),
        Value::String(value) => text(value),
        // The smallest array has room for four values.
        Value::Array(values) => {
            let fields = 3 * std::mem::size_of::<Value>();
            128 + values.iter().map(|v| fields + json(v)).sum::<usize>()
        }
        // A node of the map has room for eleven entries and is at least
        // almost half full, except the first.
        Value::Object(entries) => {
            let held = entries.iter().map(|(k, v)| 160 + text(k) + json(v));
            640 + held.sum::<usize>()
        }
    }
}

impl Held for Claim {
    fn held(&self) -> usize {
        let texts = [
            &self.id,
            &self.version_id,
            &self.subject,
            &self.key,
            &self.value,
        ];
        let optional = [
            &self.scope_path,
            &self.supersedes_id,
            &self.entity_id,
            &self.shape_ref,
        ];
        let origin = self.origin.as_ref().map_or(0, |origin| {
            text(&origin.kind)
                + text(&origin.source_id)
                + text(&origin.mapping_version)
                + text(&origin.row_key)
                + some(&origin.event_position)
                + some(&origin.observed_at)
                + some(&origin.evidence_id)
        });
        texts.into_iter().map(|v| text(v)).sum::<usize>()
            + optional.into_iter().map(some).sum::<usize>()
            + self.evidence.as_ref().map_or(0, json)
            + origin
    }
}

impl Held for Anchor {
    fn held(&self) -> usize {
        // The name is also the key of the map.
        text(&self.id)
            + text(&self.version_id)
            + 2 * text(&self.detail_key)
            + text(&self.locked_value)
            + some(&self.locked_at_scope)
            + self.evidence.as_ref().map_or(0, json)
    }
}

impl Held for Promise {
    fn held(&self) -> usize {
        text(&self.id)
            + text(&self.version_id)
            + text(&self.key)
            + text(&self.kind)
            + text(&self.description)
            + some(&self.origin_scope)
            + some(&self.due_scope)
    }
}

impl Held for Digest {
    fn held(&self) -> usize {
        text(&self.version_id)
            + text(&self.scope_path)
            + text(&self.content)
            + text(&self.content_hash)
    }
}

impl Held for CounterTotal {
    fn held(&self) -> usize {
        text(&self.key)
    }
}

impl Held for StoredFinding {
    fn held(&self) -> usize {
        text(&self.finding.rule_id)
            + text(&self.finding.message)
            + some(&self.finding.scope_path)
            + self.finding.detail.as_ref().map_or(0, json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PgStore;
    use munarium_core::ledger::FactQuery;
    use munarium_core::storage::{FindingsQuery, NewClaim, StorageBackend};
    use munarium_core::KernelError;
    use std::sync::Arc;

    struct Pool {
        limit: usize,
        held: AtomicUsize,
        most: AtomicUsize,
    }

    impl Pool {
        fn new(limit: usize) -> Arc<Self> {
            Arc::new(Self {
                limit,
                held: 0.into(),
                most: 0.into(),
            })
        }
    }

    impl RowMeter for Pool {
        fn take(&self, bytes: usize) -> bool {
            let next = self.held.load(Relaxed) + bytes;
            self.most.fetch_max(next, Relaxed);
            let room = next <= self.limit;
            if room {
                self.held.store(next, Relaxed);
            }
            room
        }

        fn give_back(&self, bytes: usize) {
            self.held.fetch_sub(bytes, Relaxed);
        }
    }

    #[test]
    fn an_attempt_gives_back_what_it_does_not_keep() {
        let pool = Pool::new(100);
        let held = || pool.held.load(Relaxed);
        let failed = Attempt::new(pool.as_ref());
        assert!(failed.take(60) && failed.take(30));
        failed.give_back(10);
        assert!(!failed.take(30));
        assert_eq!(held(), 80);
        drop(failed);
        assert_eq!(held(), 0);
        let good = Attempt::new(pool.as_ref());
        assert!(good.take(90));
        good.keep();
        drop(good);
        assert_eq!(held(), 90);
    }

    /// A counted read returns what the plain one returns, holds only what it
    /// returns, and ends at the first row without room.
    #[tokio::test]
    async fn rows_are_counted_and_refused_while_they_arrive() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return;
        };
        let tenant = format!("meter-{}", uuid::Uuid::new_v4().simple());
        let store = PgStore::connect_with_pool_size(&url, &tenant, 2)
            .await
            .unwrap();
        let version = store.create_version(None, None).await.unwrap();
        for n in 0..20 {
            let mut claim = NewClaim::fact("hero", &format!("k{n}"), &"v".repeat(5000));
            claim.scope_path = Some(format!("ch{}", n % 2));
            claim.evidence = Some(serde_json::json!({"page": [n, {"line": "x"}]}));
            store.append_claim(&version, claim, None).await.unwrap();
        }
        let asked = |scope: Option<&str>, limit| FactQuery {
            scope_prefix: scope.map(Into::into),
            limit,
            ..Default::default()
        };
        let all = asked(None, None);
        for q in [&all, &asked(Some("ch1"), None), &asked(None, Some(3))] {
            let pool = Pool::new(usize::MAX);
            let counted = store.clone().with_meter(pool.clone());
            let plain = store.facts_and_head(&version, q).await.unwrap();
            let same = counted.facts_and_head(&version, q).await.unwrap();
            assert_eq!(same, plain);
            assert_eq!(pool.held.load(Relaxed), size(&plain.0));
        }

        // The view builds its digests from all facts, and keeps three.
        let pool = Pool::new(usize::MAX);
        let counted = store.clone().with_meter(pool.clone());
        let plain = store.snapshot(&version, None, Some(3), None).await.unwrap();
        let same = counted.snapshot(&version, None, Some(3), None).await;
        assert_eq!(format!("{:?}", same.unwrap()), format!("{plain:?}"));
        let kept = size(&plain.facts) + size(&plain.digests);
        assert_eq!(pool.held.load(Relaxed), kept);
        assert!(pool.most.load(Relaxed) > 20 * 5000);

        let row = size(&store.slice_facts(&version, &all).await.unwrap()) / 20;
        let pool = Pool::new(4 * row);
        let counted = store.clone().with_meter(pool.clone());
        let refused = |e: Option<KernelError>| matches!(e, Some(KernelError::Overloaded(_)));
        let read = counted.facts_and_head(&version, &all).await;
        assert!(refused(read.err()));
        // It stopped at the first row without room.
        assert!(pool.most.load(Relaxed) < 6 * row);
        pool.held.store(0, Relaxed);
        let view = counted.snapshot(&version, None, Some(3), None).await;
        assert!(refused(view.err()));
        // The connections are usable afterwards.
        for _ in 0..4 {
            let few = store.slice_facts(&version, &asked(None, Some(1))).await;
            assert_eq!(few.unwrap().len(), 1);
        }
        pool.held.store(0, Relaxed);
        let none = counted.findings(&version, &FindingsQuery::default()).await;
        assert!(none.unwrap().is_empty());
        store.pool().close().await;
    }
}
