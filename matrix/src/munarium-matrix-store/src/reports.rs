// SPDX-License-Identifier: Apache-2.0
//! Read-only aggregates for the operator console.
//!
//! Every one of these is a SELECT. They live here rather than in the console
//! for one reason: a page that
//! writes its own SQL is a page that can quietly read another tenant's rows,
//! and one module is a reviewable surface where a hundred inline queries are
//! not. Every query is tenant-scoped in its WHERE clause, not by convention.
//!
//! Nothing here is on a hot path — these back a human refreshing a browser —
//! so they are written for clarity and bounded by an explicit LIMIT rather
//! than tuned.

use crate::{MatrixStore, Result};

/// One row of the queue depth summary.
#[derive(Debug, Clone)]
pub struct QueueDepth {
    pub queue: String,
    pub state: String,
    pub count: i64,
    /// Age of the OLDEST job in this state, in seconds. The number that says
    /// whether a queue is moving: a depth of 3 that is 4 seconds old is a busy
    /// system, and a depth of 3 that is 40 minutes old is a stuck worker.
    pub oldest_age_seconds: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct SyncRunRow {
    pub id: String,
    pub source_name: String,
    pub entity: String,
    pub state: String,
    pub mode: String,
    pub records_read: i64,
    pub records_rendered: i64,
    pub records_excluded: i64,
    pub documents_uploaded: i64,
    pub documents_skipped: i64,
    pub watermark: Option<String>,
    pub refusal: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CheckpointRow {
    pub source_name: String,
    pub entity: String,
    pub version: String,
    pub watermark: Option<String>,
    pub event_position: Option<String>,
    pub schema_fingerprint: Option<String>,
    pub updated_at: String,
}

/// Budget spent and held in the CURRENT hour window, per source.
#[derive(Debug, Clone)]
pub struct BudgetRow {
    pub source_name: String,
    pub held: i64,
    pub settled: i64,
    pub released: i64,
}

/// Refusals in a window, most frequent first — the "what is going wrong"
/// summary. Counted by CODE, not class: `budget_exceeded` and `schema_drift`
/// are both `invalid`-adjacent operational facts with completely different
/// remedies, and a page that grouped them would tell an operator nothing.
#[derive(Debug, Clone)]
pub struct RefusalCount {
    pub code: String,
    pub kind: String,
    pub count: i64,
}

/// One job from either queue table, for the jobs list (1.6.0).
#[derive(Debug, Clone, PartialEq)]
pub struct JobRow {
    pub id: String,
    /// `sync` or `reconcile`: the same names [`MatrixStore::queue_depth`]
    /// reports, so a depth and the jobs behind it join.
    pub queue: String,
    /// `sync`, `document`, `query-document` or `mapping`.
    pub kind: String,
    /// The source name, the document source's `name@version`, the query
    /// document's `name@version`, or the mapping name.
    pub target: String,
    /// The sync entity, the query document's slice, or the mapping's
    /// authorization class. Empty when the job has none.
    pub entity: String,
    pub state: String,
    pub attempts: i32,
    pub claimed_by: Option<String>,
    pub run_id: Option<String>,
    /// The refusal a finished job recorded, when the job table holds one.
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub scheduled_at: String,
    pub age_seconds: i64,
    /// `created_at` in microseconds since the epoch, the cursor's first half.
    pub created_us: i64,
}

/// The largest page of jobs a caller may ask for.
pub const JOB_PAGE_MAX: i64 = 200;

/// Filters for [`MatrixStore::list_jobs`]. Every filter is optional.
///
/// `limit` is the number of rows fetched, at most [`JOB_PAGE_MAX`] + 1: a
/// caller serving pages of `n` asks for `n + 1` to learn whether another page
/// follows, so the extra row must survive the clamp at the largest page.
#[derive(Debug, Clone, Default)]
pub struct JobQuery {
    pub queue: Option<String>,
    pub kind: Option<String>,
    pub state: Option<String>,
    /// Matches the target's name, with or without its `@version`.
    pub source: Option<String>,
    /// Keyset cursor: rows strictly older than `(created_us, id)`.
    pub before: Option<(i64, String)>,
    pub limit: i64,
}

/// Both queue tables as one relation, tenant-scoped inside each branch so a
/// filter added later cannot reach another tenant's rows by mistake.
///
/// A job's error is the `error_code` and `error_message` columns (migration
/// 0018) on both tables. A query-document job written before them carries
/// its refusal only in `refusal_json`, which remains the fallback there.
const JOBS_SQL: &str = "
    SELECT id, 'sync' AS queue,
           CASE WHEN is_query_document THEN 'query-document'
                WHEN is_document THEN 'document' ELSE 'sync' END AS kind,
           source_name AS target, entity, state, attempts, claimed_by, run_id,
           COALESCE(error_code, refusal_json->>'code') AS error_code,
           COALESCE(error_message, refusal_json->>'message') AS error_message,
           created_at, updated_at, scheduled_at
      FROM matrix.sync_jobs WHERE tenant_id = $1
    UNION ALL
    SELECT id, 'reconcile', 'mapping', mapping_name, COALESCE(class_name, ''), state,
           attempts, claimed_by, run_id, error_code, error_message,
           created_at, updated_at, scheduled_at
      FROM matrix.mapping_jobs WHERE tenant_id = $1";

#[derive(sqlx::FromRow)]
struct JobSqlRow {
    id: String,
    queue: String,
    kind: String,
    target: String,
    entity: String,
    state: String,
    attempts: i32,
    claimed_by: Option<String>,
    run_id: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
    created_at: String,
    updated_at: String,
    scheduled_at: String,
    age_seconds: f64,
    created_us: i64,
}

impl From<JobSqlRow> for JobRow {
    fn from(r: JobSqlRow) -> Self {
        JobRow {
            id: r.id,
            queue: r.queue,
            kind: r.kind,
            target: r.target,
            entity: r.entity,
            state: r.state,
            attempts: r.attempts,
            claimed_by: r.claimed_by,
            run_id: r.run_id,
            error_code: r.error_code,
            error_message: r.error_message,
            created_at: r.created_at,
            updated_at: r.updated_at,
            scheduled_at: r.scheduled_at,
            age_seconds: r.age_seconds.max(0.0) as i64,
            created_us: r.created_us,
        }
    }
}

/// The projection over [`JOBS_SQL`]. `EXTRACT` is `numeric` from PostgreSQL
/// 14, so both epoch values are cast to the decoded types (see M-01).
const JOBS_PROJECTION: &str = "
    SELECT id, queue, kind, target, entity, state, attempts, claimed_by, run_id,
           error_code, error_message,
           created_at::text AS created_at, updated_at::text AS updated_at,
           scheduled_at::text AS scheduled_at,
           EXTRACT(EPOCH FROM (now() - created_at))::float8 AS age_seconds,
           (EXTRACT(EPOCH FROM created_at) * 1000000)::bigint AS created_us";

impl MatrixStore {
    /// Jobs from both queue tables, newest first, one keyset page.
    ///
    /// The cursor is `(created_us, id)`: two jobs created in the same
    /// microsecond still page deterministically, and a job created while an
    /// operator pages is never shown twice.
    pub async fn list_jobs(&self, tenant: &str, q: &JobQuery) -> Result<Vec<JobRow>> {
        let (before_us, before_id) = match &q.before {
            Some((us, id)) => (Some(*us), Some(id.as_str())),
            None => (None, None),
        };
        let sql = format!(
            "{JOBS_PROJECTION} FROM ({JOBS_SQL}) j
              WHERE ($2::text IS NULL OR queue = $2)
                AND ($3::text IS NULL OR kind = $3)
                AND ($4::text IS NULL OR state = $4)
                AND ($5::text IS NULL OR target = $5 OR split_part(target, '@', 1) = $5)
                AND ($6::bigint IS NULL
                     OR ((EXTRACT(EPOCH FROM created_at) * 1000000)::bigint, id) < ($6, $7::text))
              ORDER BY created_us DESC, id DESC
              LIMIT $8"
        );
        let rows: Vec<JobSqlRow> = sqlx::query_as(&sql)
            .bind(tenant)
            .bind(&q.queue)
            .bind(&q.kind)
            .bind(&q.state)
            .bind(&q.source)
            .bind(before_us)
            .bind(before_id)
            .bind(q.limit.clamp(1, JOB_PAGE_MAX + 1))
            .fetch_all(self.pool())
            .await?;
        Ok(rows.into_iter().map(JobRow::from).collect())
    }

    /// One job by id, in this tenant only. Another tenant's job is `None`,
    /// the same answer as a job that does not exist.
    pub async fn get_job(&self, tenant: &str, id: &str) -> Result<Option<JobRow>> {
        let sql = format!("{JOBS_PROJECTION} FROM ({JOBS_SQL}) j WHERE id = $2");
        let row: Option<JobSqlRow> = sqlx::query_as(&sql)
            .bind(tenant)
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        Ok(row.map(JobRow::from))
    }
}

impl MatrixStore {
    /// `EXTRACT` returns `numeric` from PostgreSQL 14, so the age is cast to
    /// `float8` to match the decoded type; without the cast the query fails
    /// as soon as one job exists.
    pub async fn queue_depth(&self, tenant: &str) -> Result<Vec<QueueDepth>> {
        let rows: Vec<(String, String, i64, Option<f64>)> = sqlx::query_as(
            "SELECT 'sync', state, COUNT(*),
                    EXTRACT(EPOCH FROM (now() - MIN(created_at)))::float8
               FROM matrix.sync_jobs WHERE tenant_id = $1 GROUP BY state
             UNION ALL
             SELECT 'reconcile', state, COUNT(*),
                    EXTRACT(EPOCH FROM (now() - MIN(created_at)))::float8
               FROM matrix.mapping_jobs WHERE tenant_id = $1 GROUP BY state
             ORDER BY 1, 2",
        )
        .bind(tenant)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(queue, state, count, age)| QueueDepth {
                queue,
                state,
                count,
                oldest_age_seconds: age.map(|a| a as i64),
            })
            .collect())
    }

    pub async fn list_sync_runs(
        &self,
        tenant: &str,
        source: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SyncRunRow>> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            String,
            String,
            String,
            String,
            String,
            i64,
            i64,
            i64,
            i64,
            i64,
            Option<String>,
            Option<serde_json::Value>,
            String,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT id, source_name, entity, state, mode, records_read, records_rendered,
                    records_excluded, documents_uploaded, documents_skipped, watermark,
                    refusal_json, started_at::text, ended_at::text
               FROM matrix.sync_runs
              WHERE tenant_id = $1 AND ($2::text IS NULL OR source_name = $2)
              ORDER BY started_at DESC LIMIT $3",
        )
        .bind(tenant)
        .bind(source)
        .bind(limit.clamp(1, 200))
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| SyncRunRow {
                id: r.0,
                source_name: r.1,
                entity: r.2,
                state: r.3,
                mode: r.4,
                records_read: r.5,
                records_rendered: r.6,
                records_excluded: r.7,
                documents_uploaded: r.8,
                documents_skipped: r.9,
                watermark: r.10,
                // The refusal's MESSAGE, not the whole object: the console
                // shows why a run stopped, and the typed object is in the
                // journal for anything more.
                refusal: r.11.and_then(|v| {
                    v.get("message")
                        .and_then(|m| m.as_str())
                        .map(str::to_string)
                }),
                started_at: r.12,
                ended_at: r.13,
            })
            .collect())
    }

    pub async fn list_checkpoints(
        &self,
        tenant: &str,
        source: Option<&str>,
    ) -> Result<Vec<CheckpointRow>> {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
        )> = sqlx::query_as(
            "SELECT source_name, entity, version, watermark, event_position,
                    schema_fingerprint, updated_at::text
               FROM matrix.sync_checkpoints
              WHERE tenant_id = $1 AND ($2::text IS NULL OR source_name = $2)
              ORDER BY source_name, entity, version",
        )
        .bind(tenant)
        .bind(source)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| CheckpointRow {
                source_name: r.0,
                entity: r.1,
                version: r.2,
                watermark: r.3,
                event_position: r.4,
                schema_fingerprint: r.5,
                updated_at: r.6,
            })
            .collect())
    }

    /// The current hour's budget ledger. `date_trunc('hour', now())` is the
    /// same window expression `reserve_budget` uses, so the console reports
    /// the window the ceiling is actually enforced over rather than a
    /// rolling one that would disagree with it.
    ///
    /// `SUM` over a `BIGINT` column returns `numeric`, so each total is cast
    /// back to `bigint` to decode as `i64`.
    pub async fn budget_ledger(&self, tenant: &str) -> Result<Vec<BudgetRow>> {
        let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
            "SELECT source_name,
                    COALESCE(SUM(units) FILTER (WHERE state = 'held'), 0)::bigint,
                    COALESCE(SUM(units) FILTER (WHERE state = 'settled'), 0)::bigint,
                    COALESCE(SUM(units) FILTER (WHERE state = 'released'), 0)::bigint
               FROM matrix.budget_reservations
              WHERE tenant_id = $1 AND window_start = date_trunc('hour', now())
              GROUP BY source_name ORDER BY source_name",
        )
        .bind(tenant)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(source_name, held, settled, released)| BudgetRow {
                source_name,
                held,
                settled,
                released,
            })
            .collect())
    }

    pub async fn refusal_counts(&self, tenant: &str, hours: i64) -> Result<Vec<RefusalCount>> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT refusal_code, kind, COUNT(*)
               FROM matrix.journal
              WHERE tenant_id = $1
                AND refusal_code IS NOT NULL
                AND created_at > now() - make_interval(hours => $2::int)
              GROUP BY refusal_code, kind
              ORDER BY 3 DESC LIMIT 25",
        )
        .bind(tenant)
        .bind(hours.clamp(1, 720) as i32)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(code, kind, count)| RefusalCount { code, kind, count })
            .collect())
    }

    /// Outcomes per journal kind in a window — the traffic summary. Deliberately
    /// two numbers per kind (total and refused) rather than a rate: a rate over
    /// three requests is noise wearing a percentage sign, and an operator can
    /// divide.
    pub async fn activity(&self, tenant: &str, hours: i64) -> Result<Vec<(String, i64, i64)>> {
        Ok(sqlx::query_as(
            "SELECT kind, COUNT(*), COUNT(*) FILTER (WHERE refusal_code IS NOT NULL)
               FROM matrix.journal
              WHERE tenant_id = $1 AND created_at > now() - make_interval(hours => $2::int)
              GROUP BY kind ORDER BY 2 DESC",
        )
        .bind(tenant)
        .bind(hours.clamp(1, 720) as i32)
        .fetch_all(self.pool())
        .await?)
    }

    /// The latest verification on record per contract or view, whichever kind.
    /// `DISTINCT ON` because the table is append-only: every verify writes a
    /// row, and the console wants the standing answer.
    #[allow(clippy::type_complexity)]
    pub async fn latest_verifications(
        &self,
        tenant: &str,
    ) -> Result<Vec<(String, String, String, i32, i32, String)>> {
        Ok(sqlx::query_as(
            "SELECT DISTINCT ON (kind, view_name)
                    kind, view_name, fingerprint, passed, failed, verified_at::text
               FROM matrix.metric_view_verifications
              WHERE tenant_id = $1
              ORDER BY kind, view_name, verified_at DESC",
        )
        .bind(tenant)
        .fetch_all(self.pool())
        .await?)
    }
}

#[cfg(test)]
mod tests {
    //! Database-gated: each test needs a disposable PostgreSQL in
    //! `MUNARIUM_MATRIX_TEST_DATABASE_URL` and runs only under `--ignored`.
    //! Each runs under fresh tenants and deletes their rows afterwards, panic
    //! or not, so the database stays usable by the other tests of the
    //! PostgreSQL tier.

    use std::future::Future;

    use crate::{BudgetOutcome, MatrixStore};

    /// Two first migrations of an empty database at once race to create the
    /// `matrix` schema, and one fails. The tests in this module run in
    /// parallel, so they take turns migrating.
    static MIGRATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn store() -> MatrixStore {
        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL")
            .expect("MUNARIUM_MATRIX_TEST_DATABASE_URL names a disposable PostgreSQL");
        let store = MatrixStore::connect(&url, 2).await.unwrap();
        {
            let _turn = MIGRATE.lock().await;
            store.migrate().await.unwrap();
        }
        store
    }

    async fn remove_tenants(store: &MatrixStore, tenants: &[&str]) {
        for table in ["sync_jobs", "mapping_jobs", "budget_reservations"] {
            for tenant in tenants {
                sqlx::query(&format!("DELETE FROM matrix.{table} WHERE tenant_id = $1"))
                    .bind(tenant)
                    .execute(store.pool())
                    .await
                    .unwrap();
            }
        }
    }

    /// Run `body` with a fresh tenant and a second tenant whose rows must not
    /// appear, then delete both tenants' rows whether `body` passed or
    /// panicked. Workers claim queued jobs across tenants, so a job left
    /// behind would be claimed by another test that shares the database. The
    /// body runs as its own task so that a panic in it comes back here as a
    /// value, the rows are removed, and only then is the panic resumed.
    async fn with_tenants<F, Fut>(body: F)
    where
        F: FnOnce(MatrixStore, String, String) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let store = store().await;
        let tenant = format!("reports-{}", uuid::Uuid::new_v4().simple());
        let other = format!("{tenant}-other");
        let outcome = tokio::spawn(body(store.clone(), tenant.clone(), other.clone())).await;
        remove_tenants(&store, &[&tenant, &other]).await;
        if let Err(error) = outcome {
            match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(error) => panic!("test task did not finish: {error}"),
            }
        }
    }

    #[tokio::test]
    #[ignore = "needs a disposable PostgreSQL fixture"]
    async fn report_queue_depth_decodes_once_jobs_exist() {
        // PostgreSQL 14 and later return `numeric` from EXTRACT. Decoded as a
        // float, the query failed whenever the tenant had any job at all.
        with_tenants(|store, tenant, other| async move {
            assert!(store.queue_depth(&tenant).await.unwrap().is_empty());

            store
                .enqueue_sync(&tenant, "fixture", "records")
                .await
                .unwrap();
            store
                .enqueue_mapping(&tenant, "fixture-mapping", "")
                .await
                .unwrap();
            store
                .enqueue_sync(&other, "fixture", "records")
                .await
                .unwrap();

            let rows = store.queue_depth(&tenant).await.unwrap();
            let summary: Vec<_> = rows
                .iter()
                .map(|r| (r.queue.as_str(), r.state.as_str(), r.count))
                .collect();
            assert_eq!(
                summary,
                [("reconcile", "queued", 1), ("sync", "queued", 1)],
                "one queued job per queue, and none of the other tenant's"
            );
            for row in &rows {
                let age = row
                    .oldest_age_seconds
                    .expect("a queue with a job has an age");
                assert!((0..3600).contains(&age), "age {age}s for a job just queued");
            }
        })
        .await;
    }

    /// The hour window the budget ledger and `reserve_budget` use, read from
    /// the database's clock rather than the test's.
    async fn current_hour(store: &MatrixStore) -> String {
        let (hour,): (String,) = sqlx::query_as("SELECT date_trunc('hour', now())::text")
            .fetch_one(store.pool())
            .await
            .unwrap();
        hour
    }

    #[tokio::test]
    #[ignore = "needs a disposable PostgreSQL fixture"]
    async fn report_budget_ledger_decodes_summed_units() {
        // SUM over a BIGINT column is `numeric`; decoded as i64, the ledger
        // failed as soon as one reservation existed in the current window.
        //
        // The ledger reports the current hour only. If the hour turns while
        // an attempt runs, the reservations and the read can land in
        // different windows, so that attempt is discarded and repeated once
        // under fresh tenants; two consecutive turns are impossible.
        for attempt in 1..=2 {
            let completed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let done = completed.clone();
            with_tenants(|store, tenant, other| async move {
                let before = current_hour(&store).await;
                assert!(store.budget_ledger(&tenant).await.unwrap().is_empty());

                let reserve = |units: i64| {
                    let (store, tenant) = (&store, &tenant);
                    async move {
                        match store
                            .reserve_budget(tenant, "fixture", units, Some(1_000))
                            .await
                            .unwrap()
                        {
                            BudgetOutcome::Granted(r) => r,
                            other => panic!("expected a reservation, got {other:?}"),
                        }
                    }
                };
                reserve(7).await;
                let settled = reserve(5).await;
                store.settle_budget(&settled, Some(3)).await.unwrap();
                let released = reserve(11).await;
                store.release_budget(&released).await.unwrap();
                store
                    .reserve_budget(&other, "fixture", 13, Some(1_000))
                    .await
                    .unwrap();

                let rows = store.budget_ledger(&tenant).await.unwrap();
                if current_hour(&store).await != before {
                    return;
                }
                assert_eq!(rows.len(), 1, "one source, and none of the other tenant's");
                let row = &rows[0];
                assert_eq!(row.source_name, "fixture");
                assert_eq!((row.held, row.settled, row.released), (7, 3, 11));
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .await;
            if completed.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            assert!(attempt < 2, "the hour turned during both attempts");
        }
    }
}
