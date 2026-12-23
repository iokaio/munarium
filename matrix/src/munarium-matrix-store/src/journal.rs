// SPDX-License-Identifier: Apache-2.0
//! The journal: one row per meaningful thing Matrix did.
//!
//! Redaction is the default and the reveal is itself journaled. A journal that
//! quietly contains customer parameters and result cells is a second copy of
//! the data with none of the controls around it, so `payload_json` is written
//! only when the caller explicitly says the policy allows it.

use crate::{new_id, MatrixStore, Result};
use chrono::{DateTime, Utc};
use munarium_matrix_types::dto::JournalEntry;
use serde::{Deserialize, Serialize};
use sqlx::{PgExecutor, Postgres, QueryBuilder};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalRecord {
    pub kind: String,
    pub source_name: Option<String>,
    pub asset_ref: Option<String>,
    pub asset_kind: Option<String>,
    pub request_id: Option<String>,
    #[serde(default)]
    pub decision_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    pub actor: Option<String>,
    /// The operator's display claim (1.6.0). `None` for a static caller.
    #[serde(default)]
    pub actor_display: Option<String>,
    pub via: Option<String>,
    /// The Server console session a shared-credential call named. Kept in
    /// the payload, which never makes the row count as unredacted: it is an
    /// audit reference, not request data.
    #[serde(default)]
    pub console_session: Option<String>,
    pub outcome: String,
    pub refusal_class: Option<String>,
    pub refusal_code: Option<String>,
    pub rows_out: Option<i64>,
    pub bytes_out: Option<i64>,
    pub duration_ms: Option<i64>,
    pub evidence_id: Option<String>,
    /// Only ever `Some` when the caller has decided the policy permits it.
    pub payload: Option<serde_json::Value>,
    /// For an `execute` row (2026-08-30): the source's statement window and
    /// the seal call, so `duration_ms` minus both is Matrix's own share.
    pub source_ms: Option<i64>,
    pub seal_ms: Option<i64>,
}

impl JournalRecord {
    pub fn new(kind: &str, outcome: &str) -> Self {
        Self {
            kind: kind.to_string(),
            source_name: None,
            asset_ref: None,
            asset_kind: None,
            request_id: None,
            decision_id: None,
            reason: None,
            actor: None,
            actor_display: None,
            via: None,
            console_session: None,
            outcome: outcome.to_string(),
            refusal_class: None,
            refusal_code: None,
            rows_out: None,
            bytes_out: None,
            duration_ms: None,
            evidence_id: None,
            payload: None,
            source_ms: None,
            seal_ms: None,
        }
    }

    pub fn source(mut self, s: impl Into<String>) -> Self {
        self.source_name = Some(s.into());
        self
    }
    pub fn asset(mut self, kind: &str, asset_ref: impl Into<String>) -> Self {
        self.asset_kind = Some(kind.to_owned());
        self.asset_ref = Some(asset_ref.into());
        self
    }

    /// Preserve an audit reference whose asset kind is unknown or inapplicable.
    pub fn untyped_ref(mut self, reference: impl Into<String>) -> Self {
        self.asset_kind = None;
        self.asset_ref = Some(reference.into());
        self
    }
    pub fn request(mut self, s: Option<String>) -> Self {
        self.request_id = s;
        self
    }
    pub fn decision(mut self, id: &str, reason: Option<&str>) -> Self {
        self.decision_id = Some(id.to_owned());
        self.reason = reason.map(str::to_owned);
        self
    }

    pub fn actor(mut self, s: Option<String>) -> Self {
        self.actor = s;
        self
    }
    pub fn actor_display(mut self, s: Option<String>) -> Self {
        self.actor_display = s;
        self
    }
    pub fn console_session(mut self, s: Option<String>) -> Self {
        self.console_session = s;
        self
    }
    pub fn via(mut self, s: &str) -> Self {
        self.via = Some(s.to_string());
        self
    }
    pub fn duration(mut self, ms: u128) -> Self {
        self.duration_ms = Some(ms as i64);
        self
    }

    /// The two pieces of an execute's time that are not Matrix's (2026-08-30).
    pub fn timings(mut self, source_ms: u64, seal_ms: u64) -> Self {
        self.source_ms = Some(source_ms as i64);
        self.seal_ms = Some(seal_ms as i64);
        self
    }
    pub fn evidence(mut self, id: Option<String>) -> Self {
        self.evidence_id = id;
        self
    }
    pub fn rows(mut self, n: usize) -> Self {
        self.rows_out = Some(n as i64);
        self
    }
    pub fn bytes(mut self, n: usize) -> Self {
        self.bytes_out = Some(n as i64);
        self
    }

    /// Record a refusal. Takes the whole refusal so the class and code cannot
    /// drift apart at a call site.
    pub fn refused(mut self, r: &munarium_matrix_core::Refusal) -> Self {
        self.outcome = "refused".into();
        self.refusal_class = Some(r.class.as_str().to_string());
        self.refusal_code = Some(r.code.clone());
        self
    }

    /// Record a refusal that is not a typed [`Refusal`]: a role check's
    /// `forbidden`, an asset that failed validation, a name that does not
    /// exist (1.6.0). The class is one of the six refusal classes, so a
    /// reader filters these rows exactly like typed ones.
    ///
    /// [`Refusal`]: munarium_matrix_core::Refusal
    pub fn refused_as(mut self, class: &str, code: &str) -> Self {
        self.outcome = "refused".into();
        self.refusal_class = Some(class.to_string());
        self.refusal_code = Some(code.to_string());
        self
    }

    /// Record an operation that broke rather than refused: a store or
    /// internal error. It carries no code, so `?refusals=true` leaves it out.
    pub fn failed(mut self) -> Self {
        self.outcome = "failed".into();
        self.refusal_class = None;
        self.refusal_code = None;
        self
    }
}

#[derive(Debug, Clone, Default)]
pub struct JournalQuery {
    pub kind: Option<String>,
    pub source_name: Option<String>,
    pub refusals_only: bool,
    pub before: Option<DateTime<Utc>>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub asset_ref: Option<String>,
    pub request_id: Option<String>,
    pub cursor: Option<JournalCursor>,
    pub limit: i64,
}

pub const JOURNAL_PAGE_MAX: i64 = 500;

#[derive(Debug, Clone)]
pub struct JournalCursor {
    pub created_at: DateTime<Utc>,
    pub id: String,
}

fn journal_select<'a>(
    tenant: &'a str,
    q: &'a JournalQuery,
    limit: i64,
) -> QueryBuilder<'a, Postgres> {
    let mut sql = QueryBuilder::new(
        "SELECT id, kind, source_name, asset_ref, asset_kind, request_id, decision_id, reason, actor, actor_display, via, outcome,
                refusal_code, rows_out, bytes_out, duration_ms, evidence_id, redacted,
                j.created_at::text AS created_at, j.created_at AS cursor_at, source_ms, seal_ms
           FROM matrix.journal j WHERE j.tenant_id = ",
    );
    sql.push_bind(tenant);
    // Emit only active predicates so generic prepared plans can use the indexes.
    for (predicate, value) in [
        (" AND kind = ", q.kind.as_deref()),
        (" AND source_name = ", q.source_name.as_deref()),
        (" AND asset_ref = ", q.asset_ref.as_deref()),
        (" AND request_id = ", q.request_id.as_deref()),
    ] {
        if let Some(value) = value {
            sql.push(predicate).push_bind(value);
        }
    }
    if q.refusals_only {
        sql.push(" AND refusal_code IS NOT NULL");
    }
    for (predicate, value) in [
        (" AND j.created_at < ", q.before),
        (" AND j.created_at >= ", q.from),
        (" AND j.created_at <= ", q.to),
    ] {
        if let Some(value) = value {
            sql.push(predicate).push_bind(value);
        }
    }
    if let Some(cursor) = &q.cursor {
        sql.push(" AND (j.created_at, j.id) < (")
            .push_bind(cursor.created_at)
            .push(", ")
            .push_bind(&cursor.id)
            .push(")");
    }
    sql.push(" ORDER BY j.created_at DESC, j.id DESC LIMIT ")
        .push_bind(limit);
    sql
}

impl MatrixStore {
    pub async fn journal(&self, tenant: &str, rec: JournalRecord) -> Result<String> {
        Self::write_journal(self.pool(), tenant, rec).await
    }

    pub async fn write_journal<'e>(
        executor: impl PgExecutor<'e>,
        tenant: &str,
        rec: JournalRecord,
    ) -> Result<String> {
        let id = new_id("jrn");
        // Redaction describes request data. The console session reference
        // rides in the payload but is not request data, so it is decided
        // before the reference is added.
        let redacted = rec.payload.is_none();
        let payload = match (&rec.console_session, rec.payload.clone()) {
            (None, payload) => payload,
            (Some(session), Some(serde_json::Value::Object(mut map))) => {
                map.insert("console_session".into(), session.clone().into());
                Some(serde_json::Value::Object(map))
            }
            (Some(session), Some(other)) => Some(serde_json::json!({
                "console_session": session,
                "data": other,
            })),
            (Some(session), None) => Some(serde_json::json!({ "console_session": session })),
        };
        sqlx::query(
            "INSERT INTO matrix.journal
               (id, tenant_id, kind, source_name, asset_ref, request_id, actor, via, outcome,
                refusal_class, refusal_code, rows_out, bytes_out, duration_ms, evidence_id,
                payload_json, redacted, source_ms, seal_ms, actor_display, asset_kind, decision_id, reason)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23)",
        )
        .bind(&id)
        .bind(tenant)
        .bind(&rec.kind)
        .bind(&rec.source_name)
        .bind(&rec.asset_ref)
        .bind(&rec.request_id)
        .bind(&rec.actor)
        .bind(&rec.via)
        .bind(&rec.outcome)
        .bind(&rec.refusal_class)
        .bind(&rec.refusal_code)
        .bind(rec.rows_out)
        .bind(rec.bytes_out)
        .bind(rec.duration_ms)
        .bind(&rec.evidence_id)
        .bind(&payload)
        .bind(redacted)
        .bind(rec.source_ms)
        .bind(rec.seal_ms)
        .bind(&rec.actor_display)
        .bind(&rec.asset_kind)
        .bind(&rec.decision_id)
        .bind(&rec.reason)
        .execute(executor)
        .await?;
        Ok(id)
    }

    pub async fn list_journal(&self, tenant: &str, q: &JournalQuery) -> Result<Vec<JournalEntry>> {
        let limit = q.limit.clamp(1, JOURNAL_PAGE_MAX);
        let rows = self.read_journal(tenant, q, limit).await?;
        Ok(rows.into_iter().map(|(entry, _)| entry).collect())
    }

    pub async fn list_journal_page(
        &self,
        tenant: &str,
        q: &JournalQuery,
    ) -> Result<(Vec<JournalEntry>, Option<JournalCursor>)> {
        let limit = q.limit.clamp(1, JOURNAL_PAGE_MAX);
        let mut rows = self.read_journal(tenant, q, limit + 1).await?;
        let next = if rows.len() as i64 > limit {
            rows.pop();
            rows.last().map(|(entry, created_at)| JournalCursor {
                created_at: *created_at,
                id: entry.id.clone(),
            })
        } else {
            None
        };
        Ok((rows.into_iter().map(|(entry, _)| entry).collect(), next))
    }

    async fn read_journal(
        &self,
        tenant: &str,
        q: &JournalQuery,
        limit: i64,
    ) -> Result<Vec<(JournalEntry, DateTime<Utc>)>> {
        // A named row rather than a tuple: sqlx implements `FromRow` for
        // tuples up to sixteen elements, and the timing columns (2026-08-30)
        // took this one to seventeen.
        #[derive(sqlx::FromRow)]
        struct Row {
            id: String,
            kind: String,
            source_name: Option<String>,
            asset_ref: Option<String>,
            asset_kind: Option<String>,
            request_id: Option<String>,
            decision_id: Option<String>,
            reason: Option<String>,
            actor: Option<String>,
            actor_display: Option<String>,
            via: Option<String>,
            outcome: String,
            refusal_code: Option<String>,
            rows_out: Option<i64>,
            bytes_out: Option<i64>,
            duration_ms: Option<i64>,
            evidence_id: Option<String>,
            redacted: bool,
            created_at: String,
            cursor_at: DateTime<Utc>,
            source_ms: Option<i64>,
            seal_ms: Option<i64>,
        }
        let rows: Vec<Row> = journal_select(tenant, q, limit)
            .build_query_as()
            .fetch_all(self.pool())
            .await?;

        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    JournalEntry {
                        id: r.id,
                        kind: r.kind,
                        tenant: tenant.to_string(),
                        source: r.source_name,
                        asset_ref: r.asset_ref,
                        asset_kind: r.asset_kind,
                        request_id: r.request_id,
                        decision_id: r.decision_id,
                        reason: r.reason,
                        actor: r.actor,
                        actor_display: r.actor_display,
                        via: r.via,
                        outcome: r.outcome,
                        refusal_code: r.refusal_code,
                        rows: r.rows_out.map(|v| v as u64),
                        bytes: r.bytes_out.map(|v| v as u64),
                        duration_ms: r.duration_ms.map(|v| v as u64),
                        evidence_id: r.evidence_id,
                        created_at: r.created_at,
                        redacted: r.redacted,
                        source_ms: r.source_ms.map(|v| v as u64),
                        seal_ms: r.seal_ms.map(|v| v as u64),
                    },
                    r.cursor_at,
                )
            })
            .collect())
    }
}

/// The `via` values that mean "applied in place from an operator console".
///
/// `admin-ui` is the Matrix console of 1.5 and is kept so its history still
/// reads as drift; the two `server-console` values are Server's unified
/// console from 1.6.0, with and without a verified operator.
pub const CONSOLE_VIAS: [&str; 3] = ["admin-ui", "server-console", "server-console-shared"];

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
    async fn journal_pages_by_instant_across_the_dst_fallback() {
        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
        let store = MatrixStore::connect(&url, 1).await.unwrap();
        store.migrate().await.unwrap();
        sqlx::query("SET TIME ZONE 'America/New_York'")
            .execute(store.pool())
            .await
            .unwrap();
        let tenant = new_id("journal-dst");
        let mut ids = Vec::new();
        for at in ["2026-11-01T01:55:00-04:00", "2026-11-01T01:05:00-05:00"] {
            let id = store
                .journal(&tenant, JournalRecord::new("verify", "ok"))
                .await
                .unwrap();
            sqlx::query("UPDATE matrix.journal SET created_at = $1 WHERE id = $2")
                .bind(at.parse::<DateTime<Utc>>().unwrap())
                .bind(&id)
                .execute(store.pool())
                .await
                .unwrap();
            ids.push(id);
        }
        let mut query = JournalQuery {
            limit: 1,
            ..Default::default()
        };
        let (first, next) = store.list_journal_page(&tenant, &query).await.unwrap();
        assert_eq!(first[0].id, ids[1]);
        assert!(first[0].created_at.contains("01:05:00-05"));
        query.cursor = next;
        assert!(query.cursor.is_some());
        let (second, next) = store.list_journal_page(&tenant, &query).await.unwrap();
        assert_eq!(second[0].id, ids[0]);
        assert!(next.is_none());
    }

    #[tokio::test]
    #[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
    async fn journal_drift_uses_the_kind_index_in_custom_and_generic_plans() {
        use sqlx::Executor;

        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
        let store = MatrixStore::connect(&url, 1).await.unwrap();
        store.migrate().await.unwrap();
        let mut tx = store.pool().begin().await.unwrap();
        tx.execute(
            "INSERT INTO matrix.journal
                (id, tenant_id, kind, outcome, asset_ref, asset_kind, via, created_at)
             SELECT 'explain-drift-' || n,
                    CASE WHEN n <= 2000 THEN 'drift-plan' ELSE 'drift-' || (n % 100) END,
                    CASE WHEN n <= 12000 THEN 'apply' ELSE 'verify' END, 'ok',
                    'example@1', CASE WHEN n = 1 THEN 'DataSource' ELSE 'QueryDocument' END,
                    CASE WHEN n = 1 THEN 'admin-ui' ELSE 'api' END,
                    '2026-12-01T00:00:00Z'::timestamptz + n * INTERVAL '1 second'
             FROM generate_series(1, 20000) AS n",
        )
        .await
        .unwrap();
        tx.execute("ANALYZE matrix.journal").await.unwrap();
        tx.execute(format!("PREPARE drift_plan AS {DRIFT_QUERY}").as_str())
            .await
            .unwrap();
        for mode in ["force_custom_plan", "force_generic_plan"] {
            tx.execute(format!("SET LOCAL plan_cache_mode = {mode}").as_str())
                .await
                .unwrap();
            let plan: Vec<String> = sqlx::query_scalar(
                "EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF)
                 EXECUTE drift_plan('drift-plan', ARRAY['admin-ui', 'server-console', 'server-console-shared'])",
            )
            .fetch_all(&mut *tx)
            .await
            .unwrap();
            assert!(
                plan.iter()
                    .any(|line| line.contains("idx_journal_apply_asset_kind")
                        && line.contains("loops=1")),
                "{mode}: {plan:#?}"
            );
            assert!(
                plan.iter()
                    .any(|line| line.contains("Index Cond:") && line.contains("tenant_id =")),
                "{mode}: {plan:#?}"
            );
        }
        tx.execute("DEALLOCATE drift_plan").await.unwrap();
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    #[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
    async fn journal_uses_indexes_in_custom_and_generic_prepared_plans() {
        use sqlx::Executor;

        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
        let store = MatrixStore::connect(&url, 1).await.unwrap();
        store.migrate().await.unwrap();
        let mut tx = store.pool().begin().await.unwrap();
        tx.execute(
            "INSERT INTO matrix.journal
                (id, tenant_id, kind, outcome, created_at, source_name, request_id, asset_ref)
             SELECT 'explain-journal-' || n,
                    CASE WHEN n <= 100000 THEN 'plan-tenant' ELSE 'plan-' || (n % 100) END,
                    'verify', 'ok', '2026-12-01T00:00:00Z'::timestamptz + n * INTERVAL '1 second',
                    CASE WHEN n = 1 THEN 'rare-source' ELSE 'common' END,
                    'request-' || n,
                    CASE WHEN n = 1 THEN 'rare-asset@1' ELSE 'common@1' END
             FROM generate_series(1, 110000) AS n",
        )
        .await
        .unwrap();
        tx.execute("ANALYZE matrix.journal").await.unwrap();
        for (query, args, index) in [
            (
                JournalQuery::default(),
                "'plan-tenant', 11",
                "idx_journal_tenant_created",
            ),
            (
                JournalQuery {
                    source_name: Some("rare-source".into()),
                    ..Default::default()
                },
                "'plan-tenant', 'rare-source', 11",
                "idx_journal_source",
            ),
            (
                JournalQuery {
                    request_id: Some("request-1".into()),
                    ..Default::default()
                },
                "'plan-tenant', 'request-1', 11",
                "idx_journal_request",
            ),
            (
                JournalQuery {
                    asset_ref: Some("rare-asset@1".into()),
                    ..Default::default()
                },
                "'plan-tenant', 'rare-asset@1', 11",
                "idx_journal_asset",
            ),
        ] {
            let sql = journal_select("plan-tenant", &query, 11);
            tx.execute("SET LOCAL plan_cache_mode = auto")
                .await
                .unwrap();
            tx.execute(format!("PREPARE journal_plan AS {}", sql.sql()).as_str())
                .await
                .unwrap();
            let execute = format!("EXECUTE journal_plan({args})");
            let explain = format!("EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF) {execute}");
            for stage in ["initial", "after six executions", "forced generic"] {
                if stage == "after six executions" {
                    for _ in 0..6 {
                        tx.execute(execute.as_str()).await.unwrap();
                    }
                }
                if stage == "forced generic" {
                    tx.execute("SET LOCAL plan_cache_mode = force_generic_plan")
                        .await
                        .unwrap();
                }
                let plan: Vec<String> = sqlx::query_scalar(&explain)
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap();
                let plan = plan.join("\n");
                assert!(plan.contains(index), "{stage}: expected {index}\n{plan}");
                assert!(!plan.contains("Seq Scan"), "{stage}: {plan}");
                println!("{stage}: {index}\n{plan}");
            }
            tx.execute("DEALLOCATE journal_plan").await.unwrap();
        }
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    #[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
    async fn journal_filters_and_pages_in_postgres() {
        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
        let store = MatrixStore::connect(&url, 2).await.unwrap();
        store.migrate().await.unwrap();
        let tenant = new_id("journal-test");
        let other = new_id("journal-test");
        let at = |value: &str| value.parse::<DateTime<Utc>>().unwrap();
        let early = at("2026-12-07T00:00:00Z");
        let tied = at("2026-12-07T00:00:01.123456Z");
        let late = at("2026-12-07T00:00:02Z");
        let mut ids = Vec::new();
        for (owner, time, asset, request) in [
            (&tenant, early, "crm@1", "r1"),
            (&tenant, tied, "crm@2", "r1"),
            (&tenant, tied, "crm@2", "r2"),
            (&tenant, late, "crm@3", "r2"),
            (&other, tied, "crm@2", "r2"),
        ] {
            let id = store
                .journal(
                    owner,
                    JournalRecord::new("verify", "ok")
                        .asset("DataSource", asset)
                        .request(Some(request.into())),
                )
                .await
                .unwrap();
            sqlx::query("UPDATE matrix.journal SET created_at = $1 WHERE id = $2")
                .bind(time)
                .bind(&id)
                .execute(store.pool())
                .await
                .unwrap();
            ids.push(id);
        }
        let mut tied_ids = vec![ids[1].clone(), ids[2].clone()];
        tied_ids.sort_unstable_by(|a, b| b.cmp(a));
        let mut from_ids = vec![ids[3].clone()];
        from_ids.extend(tied_ids.clone());
        let mut to_ids = tied_ids.clone();
        to_ids.push(ids[0].clone());
        for (query, expected) in [
            (
                JournalQuery {
                    from: Some(tied),
                    ..Default::default()
                },
                from_ids,
            ),
            (
                JournalQuery {
                    to: Some(tied),
                    ..Default::default()
                },
                to_ids,
            ),
            (
                JournalQuery {
                    asset_ref: Some("crm@2".into()),
                    ..Default::default()
                },
                tied_ids.clone(),
            ),
            (
                JournalQuery {
                    request_id: Some("r2".into()),
                    ..Default::default()
                },
                vec![ids[3].clone(), ids[2].clone()],
            ),
        ] {
            let (entries, next) = store
                .list_journal_page(&tenant, &JournalQuery { limit: 10, ..query })
                .await
                .unwrap();
            assert_eq!(
                entries.into_iter().map(|e| e.id).collect::<Vec<_>>(),
                expected
            );
            assert!(next.is_none());
        }

        let mut query = JournalQuery {
            from: Some(tied),
            to: Some(tied),
            asset_ref: Some("crm@2".into()),
            limit: 1,
            ..Default::default()
        };
        let (first, cursor) = store.list_journal_page(&tenant, &query).await.unwrap();
        assert_eq!(first[0].id, tied_ids[0]);
        query.cursor = Some(cursor.expect("second matching row at the same timestamp"));
        let (second, cursor) = store.list_journal_page(&tenant, &query).await.unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].id, tied_ids[1]);
        assert!(cursor.is_none());

        // The lookahead still works when the requested page is at the maximum.
        let bulk = new_id("journal-bulk");
        sqlx::query(
            "INSERT INTO matrix.journal (id, tenant_id, kind, outcome, created_at)
             SELECT $1 || '-' || n, $1, 'verify', 'ok', $2
             FROM generate_series(1, $3) AS n",
        )
        .bind(&bulk)
        .bind(tied)
        .bind(JOURNAL_PAGE_MAX as i32 + 1)
        .execute(store.pool())
        .await
        .unwrap();
        let mut query = JournalQuery {
            limit: JOURNAL_PAGE_MAX,
            ..Default::default()
        };
        let (first, cursor) = store.list_journal_page(&bulk, &query).await.unwrap();
        assert_eq!(first.len() as i64, JOURNAL_PAGE_MAX);
        query.cursor = Some(cursor.expect("one row beyond a full page"));
        let (last, cursor) = store.list_journal_page(&bulk, &query).await.unwrap();
        assert_eq!(last.len(), 1);
        assert!(first.iter().all(|e| e.id != last[0].id));
        assert!(cursor.is_none());
    }
}

/// An asset whose LATEST successful apply came through an operator console
///: the deployment holds bytes the repository does not, until the
/// exported bundle lands and is applied from it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DriftedAsset {
    pub kind: Option<String>,
    pub asset_ref: String,
    pub request_id: Option<String>,
    pub decision_id: Option<String>,
    pub applied_at: String,
}

impl DriftedAsset {
    /// Older consoles carried the decision in the request-id field.
    pub fn console_decision_id(&self) -> Option<&str> {
        self.decision_id.as_deref().or(self.request_id.as_deref())
    }
}

// Compute both identities over successful applies before filtering to console
// activity. Windowing the tenant's apply history avoids a separate history
// lookup for each console row, including when many applies share a reference.
const DRIFT_QUERY: &str =
    "SELECT asset_kind AS kind, asset_ref, request_id, decision_id, created_at::text AS applied_at
       FROM (
             SELECT asset_kind, asset_ref, request_id, decision_id, created_at, via,
                    max(created_at) OVER (PARTITION BY asset_ref, asset_kind) AS latest_typed,
                    max(created_at) OVER (PARTITION BY asset_ref) AS latest_untyped
               FROM matrix.journal
              WHERE tenant_id = $1 AND kind = 'apply' AND outcome = 'ok'
                AND asset_ref IS NOT NULL
            ) applies
      WHERE via = ANY($2)
        AND created_at = CASE WHEN asset_kind IS NULL THEN latest_untyped ELSE latest_typed END
      ORDER BY applies.created_at DESC";

impl MatrixStore {
    /// Console applies without a later successful apply for the same asset.
    /// A legacy console apply can only be matched by reference, so any kind
    /// clears it and the report retains its unknown kind until then.
    pub async fn drifted_assets(&self, tenant: &str) -> Result<Vec<DriftedAsset>> {
        Ok(sqlx::query_as(DRIFT_QUERY)
            .bind(tenant)
            .bind(&CONSOLE_VIAS[..])
            .fetch_all(self.pool())
            .await?)
    }
}
