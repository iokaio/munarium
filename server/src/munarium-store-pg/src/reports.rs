// SPDX-License-Identifier: Apache-2.0
//! Counts and lists over the recorded work of one tenant, for the reports
//! and the console. Nothing here writes, and no table holds a prepared
//! total, so each call reads the rows of its time span.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::{types::Severity, Result};
use serde_json::Value;
use sqlx::{PgExecutor, PgPool, Postgres, Transaction};

/// The time of a row for a cursor: RFC 3339 in UTC with all microseconds of
/// the column, so that the cursor finds the same row again.
pub const CURSOR_TS_SQL: &str = r#"'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'"#;

/// The time and the snapshot that fix which rows a ranked report counts on all
/// its pages.
pub async fn snapshot(pool: &PgPool) -> Result<(DateTime<Utc>, String)> {
    sqlx::query_as("SELECT now(), pg_current_snapshot()::text")
        .fetch_one(pool)
        .await
        .map_err(storage_err)
}

/// Whether PostgreSQL wrote these values of a cursor in this form.
pub async fn is_canonical(
    pool: &PgPool,
    snapshot: &str,
    token_total: Option<&str>,
) -> Result<bool> {
    let read = sqlx::query_scalar(
        "SELECT $1::text::pg_snapshot::text = $1 AND
                       ($2::text IS NULL OR $2::numeric::text = $2)",
    )
    .bind(snapshot)
    .bind(token_total)
    .fetch_one(pool)
    .await;
    match read {
        Err(sqlx::Error::Database(e)) if e.code().is_some_and(|c| c.starts_with("22")) => Ok(false),
        read => read.map_err(storage_err),
    }
}

/// PostgreSQL retains the original low xmin bits on frozen tuples. Product
/// inserts use now() at transaction start. Older rows predate this page.
/// For recent rows use the current query's epoch, or the preceding epoch
/// if the raw ID is above the low word of the query's upper bound. This
/// assumes fewer than 2^32 transactions per day and no day-long insert.
/// Arguments are fixed SQL fragments. All cursor values are bound separately.
pub fn visible_sql(raw: &str, created: &str, at: &str, snap: &str, next: &str) -> String {
    format!("(CASE WHEN {created} < {at}::timestamptz - interval '24 hours' THEN TRUE
                WHEN {raw}::text::numeric < 3 THEN TRUE
                ELSE pg_visible_in_snapshot(
                    greatest(2, {next} - mod({next} + 4294967296 - {raw}::text::numeric, 4294967296))::text::xid8,
                    {snap}::text::pg_snapshot)
              END)")
}

fn visible(table: &str, at: &str, snap: &str) -> String {
    visible_sql(
        &format!("{table}xmin"),
        &format!("{table}created_at"),
        at,
        snap,
        "(SELECT pg_snapshot_xmax(pg_current_snapshot())::text::numeric)",
    )
}

/// The rows that a page of a ranked report counts.
#[derive(Clone, Copy)]
pub struct Population<'a> {
    pub at: DateTime<Utc>,
    pub snapshot: &'a str,
    /// One more than the page shows. Without it, all rows.
    pub fetch: Option<i64>,
}

/// From and to, the second one excluded.
pub type Span = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UsageBy<'a> {
    User,
    Session,
    Runbook,
    /// Only collections with one of these IDs or names, if given.
    Collection(Option<&'a [String]>),
}

/// Token sums are decimal numbers, which can exceed a ledger counter.
#[derive(sqlx::FromRow)]
pub struct Usage {
    pub key: String,
    pub interactions: i64,
    pub turns: i64,
    pub itok: String,
    pub otok: String,
    pub avg_latency: Option<f64>,
    /// Answers that were reused.
    pub certified: i64,
}

/// Most interactions first, then by key. `after` is the last row shown.
pub async fn usage(
    pool: &PgPool,
    tenant: &str,
    by: UsageBy<'_>,
    (from, to): Span,
    rows: Population<'_>,
    after: Option<(i64, &str)>,
) -> Result<Vec<Usage>> {
    let collections = matches!(by, UsageBy::Collection(_));
    // Two aggregates joined by the grouping key: interaction counts/latency
    // and turn/token spend. Each grouping has its own key expressions.
    let (ikey, tkey_join, tkey, group) = match by {
        UsageBy::User => ("i.uid", "", "t.uid", "uid"),
        UsageBy::Session => ("i.session_id", "", "t.session_id", "session_id"),
        UsageBy::Runbook => (
            "i.runbook_ref",
            "JOIN sessions s ON s.tenant_id = t.tenant_id AND s.id = t.session_id",
            "s.runbook_ref",
            "runbook_ref",
        ),
        UsageBy::Collection(_) => ("", "", "", "unnest(collections)"),
    };
    let include = visible("", "$8", "$4");
    let sql = if collections {
        // Unnest the interaction's collection list; turns join through the
        // same unnest on session_turns.collections_searched.
        format!(
            "WITH i AS (
            SELECT unnest(collection_ids) AS key, latency_ms
              FROM interactions
             WHERE tenant_id = $1 AND collection_ids IS NOT NULL
               AND ($2::timestamptz IS NULL OR created_at >= $2)
               AND ($3::timestamptz IS NULL OR created_at <  $3)
               AND {include}
         ), t AS (
            SELECT unnest(collections_searched) AS key,
                   COALESCE((completion->>'input_tokens')::numeric, 0)  AS itok,
                   COALESCE((completion->>'output_tokens')::numeric, 0) AS otok
              FROM session_turns
             WHERE tenant_id = $1
               AND ($2::timestamptz IS NULL OR created_at >= $2)
               AND ($3::timestamptz IS NULL OR created_at <  $3)
               AND {include}
         )
         SELECT COALESCE(i.key, t.key) AS key,
                COALESCE(i.interactions, 0) AS interactions,
                COALESCE(t.turns, 0) AS turns,
                COALESCE(t.itok, 0)::text AS itok, COALESCE(t.otok, 0)::text AS otok,
                i.avg_latency
           FROM (SELECT key, count(*) AS interactions, avg(latency_ms)::float8 AS avg_latency
                   FROM i GROUP BY key) i
           FULL OUTER JOIN
                (SELECT key, count(*) AS turns, sum(itok) AS itok, sum(otok) AS otok
                   FROM t GROUP BY key) t USING (key)
          WHERE $9::text[] IS NULL OR COALESCE(i.key,t.key)=ANY($9)"
        )
    } else {
        let interactions = visible("i.", "$8", "$4");
        let turns = visible("t.", "$8", "$4");
        format!(
            "SELECT COALESCE(i.key, t.key) AS key,
                    COALESCE(i.interactions, 0) AS interactions,
                    COALESCE(t.turns, 0) AS turns,
                    COALESCE(t.itok, 0)::text AS itok, COALESCE(t.otok, 0)::text AS otok,
                    i.avg_latency
               FROM (SELECT {ikey} AS key, count(*) AS interactions,
                            avg(i.latency_ms)::float8 AS avg_latency
                       FROM interactions i
                      WHERE i.tenant_id = $1 AND {ikey} IS NOT NULL
                        AND ($2::timestamptz IS NULL OR i.created_at >= $2)
                        AND ($3::timestamptz IS NULL OR i.created_at <  $3)
                        AND {interactions}
                      GROUP BY {ikey}) i
               FULL OUTER JOIN
                    (SELECT {tkey} AS key, count(*) AS turns,
                            sum(COALESCE((t.completion->>'input_tokens')::numeric, 0)) AS itok,
                            sum(COALESCE((t.completion->>'output_tokens')::numeric, 0)) AS otok
                       FROM session_turns t {tkey_join}
                      WHERE t.tenant_id = $1
                        AND ($2::timestamptz IS NULL OR t.created_at >= $2)
                        AND ($3::timestamptz IS NULL OR t.created_at <  $3)
                        AND {turns}
                      GROUP BY {tkey}) t USING (key)"
        )
    };
    // Count only completed reuses. Their question text and evidence never
    // enter these usage rows. Interactions can expire before the usage
    // record, so apply the collection policy to usage-only keys as well.
    let policy = if collections {
        "WHERE $9::text[] IS NULL OR key=ANY($9)"
    } else {
        ""
    };
    // Reuses belong to the same insert snapshot as interactions and turns.
    // Include usage-only keys before applying the continuation and page limit.
    let sql = format!(
        "WITH base AS ({sql}), reused AS (
        SELECT key,count(*) AS n FROM (
          SELECT {group} AS key FROM certified_answer_usage
           WHERE tenant_id=$1 AND ($2::timestamptz IS NULL OR created_at>=$2)
           AND ($3::timestamptz IS NULL OR created_at<$3) AND {include}
        ) u WHERE key IS NOT NULL GROUP BY key)
        SELECT key,COALESCE(base.interactions,0) AS interactions,COALESCE(base.turns,0) AS turns,
               COALESCE(base.itok,'0') AS itok,COALESCE(base.otok,'0') AS otok,
               base.avg_latency,COALESCE(reused.n,0) AS certified
        FROM base FULL OUTER JOIN reused USING(key) {policy}"
    );
    let sql = format!(
        "SELECT * FROM ({sql}) AS ranked
        WHERE $5::bigint IS NULL OR interactions < $5 OR (interactions=$5 AND key>$6)
        ORDER BY interactions DESC, key LIMIT $7"
    );
    let mut query = sqlx::query_as(&sql)
        .bind(tenant)
        .bind(from)
        .bind(to)
        .bind(rows.snapshot)
        .bind(after.map(|k| k.0))
        .bind(after.map(|k| k.1))
        .bind(rows.fetch)
        .bind(rows.at);
    if let UsageBy::Collection(only) = by {
        query = query.bind(only);
    }
    query.fetch_all(pool).await.map_err(storage_err)
}

/// What the completions of one model used. Sums are decimal numbers.
#[derive(sqlx::FromRow)]
pub struct Cost {
    pub provider: String,
    pub model: String,
    pub turns: i64,
    pub overridden: i64,
    pub itok: String,
    pub otok: String,
    /// Both sums together, which orders the rows.
    pub total: String,
}

/// Most tokens first, then by provider and model. `after` is total, provider
/// and model of the last row shown.
pub async fn cost(
    pool: &PgPool,
    tenant: &str,
    (from, to): Span,
    rows: Population<'_>,
    after: Option<(&str, &str, &str)>,
) -> Result<Vec<Cost>> {
    let include = visible("", "$9", "$4");
    sqlx::query_as(
        &format!("WITH groups AS (SELECT completion->>'provider' AS provider,
                completion->>'model' AS model,
                count(*) AS turns,
                count(*) FILTER (WHERE (completion->'resolved'->>'was_override')::boolean) AS overridden,
                sum(COALESCE((completion->>'input_tokens')::numeric, 0))::text  AS itok,
                sum(COALESCE((completion->>'output_tokens')::numeric, 0))::text AS otok
           FROM session_turns
          WHERE tenant_id = $1 AND completion IS NOT NULL
            AND ($2::timestamptz IS NULL OR created_at >= $2)
            AND ($3::timestamptz IS NULL OR created_at <  $3)
            AND {include}
          GROUP BY 1,2)
        SELECT *, (itok::numeric+otok::numeric)::text AS total FROM groups
        WHERE $5::text IS NULL OR itok::numeric+otok::numeric < $5::numeric
           OR (itok::numeric+otok::numeric = $5::numeric AND (provider,model)>($6,$7))
        ORDER BY itok::numeric+otok::numeric DESC, provider,model LIMIT $8"),
    )
    .bind(tenant)
    .bind(from)
    .bind(to)
    .bind(rows.snapshot)
    .bind(after.map(|k| k.0))
    .bind(after.map(|k| k.1))
    .bind(after.map(|k| k.2))
    .bind(rows.fetch)
    .bind(rows.at)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Which recorded interactions to read, newest first.
#[derive(Default)]
pub struct Interactions<'a> {
    pub uid: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub runbook: Option<&'a str>,
    pub span: Span,
    pub before: Option<DateTime<Utc>>,
    pub errors_only: bool,
    /// Time and ID of the last row that was read.
    pub after: Option<(DateTime<Utc>, &'a str)>,
    /// With the captured request and response.
    pub bodies: bool,
    pub limit: i64,
}

#[derive(sqlx::FromRow)]
pub struct Interaction {
    pub id: String,
    pub uid: String,
    pub session_id: Option<String>,
    pub request_id: Option<String>,
    pub plane: String,
    pub method: String,
    pub runbook_ref: Option<String>,
    pub token_jti: Option<String>,
    pub status: Option<i32>,
    pub latency_ms: Option<i32>,
    pub request: Option<Value>,
    pub response: Option<Value>,
    pub body_links: Option<Value>,
    pub created_at: String,
}

/// Reads that all see the same rows. Nothing can be written.
pub async fn read_only(pool: &PgPool) -> Result<Transaction<'static, Postgres>> {
    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(storage_err)
}

/// The audit page. Order by the column and not by its name alone: the list casts
/// `created_at` to text, and a bare name would sort by that text, which no index serves.
const INTERACTIONS_SQL: &str = "SELECT id, uid, session_id, request_id, plane, method, runbook_ref,
                token_jti, status, latency_ms,
                CASE WHEN $12 THEN request END AS request,
                CASE WHEN $12 THEN response END AS response, created_at::text,
                CASE WHEN $12 THEN body_links END AS body_links
           FROM audit_interactions
          WHERE tenant_id = $1
            AND ($2::text IS NULL OR uid = $2)
            AND ($3::text IS NULL OR session_id = $3)
            AND ($4::text IS NULL OR runbook_ref = $4)
            AND ($5::timestamptz IS NULL OR created_at >= $5)
            AND ($6::timestamptz IS NULL OR created_at <  $6)
            AND ($8::timestamptz IS NULL OR created_at <  $8)
            AND (NOT $9 OR status >= 400)
            AND ($10::timestamptz IS NULL OR (created_at,id)<($10,$11))
          ORDER BY audit_interactions.created_at DESC,audit_interactions.id DESC LIMIT $7";

pub async fn interactions(
    db: impl PgExecutor<'_>,
    tenant: &str,
    q: &Interactions<'_>,
) -> Result<Vec<Interaction>> {
    sqlx::query_as(INTERACTIONS_SQL)
        .bind(tenant)
        .bind(q.uid)
        .bind(q.session_id)
        .bind(q.runbook)
        .bind(q.span.0)
        .bind(q.span.1)
        .bind(q.limit)
        .bind(q.before)
        .bind(q.errors_only)
        .bind(q.after.map(|k| k.0))
        .bind(q.after.map(|k| k.1))
        .bind(q.bodies)
        .fetch_all(db)
        .await
        .map_err(storage_err)
}

/// ID, runbook, state and time of the newest runs.
pub async fn recent_runs(
    pool: &PgPool,
    tenant: &str,
    limit: i64,
) -> Result<Vec<(String, String, String, String)>> {
    sqlx::query_as(
        "SELECT id, runbook_ref, state, created_at::text
           FROM runbook_runs
          WHERE tenant_id = $1
          ORDER BY runbook_runs.created_at DESC LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

#[derive(sqlx::FromRow)]
pub struct Finding {
    pub version_id: String,
    pub seq: i64,
    pub rule_id: String,
    pub severity: String,
    pub message: String,
    pub scope_path: Option<String>,
    pub recorded_at: String,
    /// `recorded_at` for a cursor.
    pub at: String,
}

/// A list of the console counts its rows up to this number. An exact count
/// reads every matching row of the tenant, and these rows only grow.
pub const COUNTED: i64 = 10_000;

/// Every severity that a finding can have. The match does not compile until a
/// new one is listed.
fn severities() -> impl Iterator<Item = Severity> {
    std::iter::successors(Some(Severity::Info), |severity| match severity {
        Severity::Info => Some(Severity::Warn),
        Severity::Warn => Some(Severity::Block),
        Severity::Block => None,
    })
}

/// The rules that the console filters by. Each has an index of its findings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RuleFamily {
    Gate,
    Matrix,
}

impl RuleFamily {
    const fn condition(self) -> &'static str {
        match self {
            Self::Gate => " AND rule_id LIKE 'gate.%'",
            Self::Matrix => " AND rule_id LIKE 'matrix.%'",
        }
    }
}

/// The findings of all lineages of a tenant, newest first.
#[derive(Clone, Copy)]
pub struct Findings {
    pub severity: Option<Severity>,
    pub rule: Option<RuleFamily>,
}

impl Findings {
    /// The conditions of the parts that a statement reads, besides the
    /// tenant: one for each severity that is asked for. Each part has an index
    /// in the order of time. The conditions are written into the statement,
    /// because one plan for any value could not use those indexes.
    fn parts(&self) -> Vec<String> {
        let rule = self.rule.map_or("", RuleFamily::condition);
        severities()
            .filter(|severity| self.severity.is_none_or(|asked| asked == *severity))
            .map(|severity| format!(" AND severity = '{}'{rule}", crate::severity_text(severity)))
            .collect()
    }

    /// $1 tenant, $2 rows, $3 until, $4 rows to leave out, $5 the rows that
    /// each part reads: both numbers together. See [`INTERACTIONS_SQL`] for
    /// the qualified sort.
    fn page_sql(&self) -> String {
        const ORDER: &str = "recorded_at DESC, seq DESC, version_id DESC, rule_id DESC,
            severity DESC, scope_path DESC NULLS LAST, message DESC";
        let parts: Vec<String> = self
            .parts()
            .into_iter()
            .map(|part| {
                format!(
                    "(SELECT version_id, seq, rule_id, severity, message, scope_path, recorded_at
                        FROM gate_findings
                       WHERE tenant_id = $1{part} AND ($3::timestamptz IS NULL OR recorded_at <= $3)
                       ORDER BY {ORDER} LIMIT $5)"
                )
            })
            .collect();
        format!(
            "SELECT version_id, seq, rule_id, severity, message, scope_path, recorded_at::text,
                to_char(recorded_at AT TIME ZONE 'UTC', {CURSOR_TS_SQL}) AS at
           FROM ({}) AS found
          ORDER BY found.recorded_at DESC, seq DESC, version_id DESC, rule_id DESC,
                   severity DESC, scope_path DESC NULLS LAST, message DESC
          LIMIT $2 OFFSET $4",
            parts.join(" UNION ALL ")
        )
    }

    /// $1 tenant, $2 the most rows to count.
    fn count_sql(&self) -> String {
        let parts: Vec<String> = self
            .parts()
            .into_iter()
            .map(|part| format!("(SELECT FROM gate_findings WHERE tenant_id = $1{part} LIMIT $2)"))
            .collect();
        format!(
            "SELECT count(*) FROM (SELECT FROM ({}) AS found LIMIT $2) AS matching",
            parts.join(" UNION ALL ")
        )
    }

    /// Up to this time, without the first `skip` of them.
    pub async fn page(
        &self,
        pool: &PgPool,
        tenant: &str,
        until: Option<DateTime<Utc>>,
        skip: i64,
        limit: i64,
    ) -> Result<Vec<Finding>> {
        sqlx::query_as(&self.page_sql())
            .bind(tenant)
            .bind(limit)
            .bind(until)
            .bind(skip)
            // A cursor can name any number of rows.
            .bind(limit.saturating_add(skip))
            .fetch_all(pool)
            .await
            .map_err(storage_err)
    }

    /// How many match, or [`COUNTED`] plus one if there are more.
    pub async fn count(&self, pool: &PgPool, tenant: &str) -> Result<i64> {
        sqlx::query_scalar(&self.count_sql())
            .bind(tenant)
            .bind(COUNTED + 1)
            .fetch_one(pool)
            .await
            .map_err(storage_err)
    }
}

/// What a tenant has, for the overview of the console.
#[derive(Debug, Default, Clone, Copy, sqlx::FromRow)]
pub struct ControlPlaneCounts {
    pub runbooks_active: i64,
    pub runbooks_total: i64,
    pub collections_active: i64,
    /// Every collection, whatever its status (the overview's empty test).
    pub collections_total: i64,
    pub sessions_open: i64,
    pub tokens_active: i64,
    pub runs_awaiting_approval: i64,
    pub runs_running: i64,
    pub findings_block_24h: i64,
}

pub async fn control_plane_counts(pool: &PgPool, tenant: &str) -> Result<ControlPlaneCounts> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM runbooks WHERE tenant_id = $1 AND status = 'active')
                  AS runbooks_active,
                (SELECT count(*) FROM runbooks WHERE tenant_id = $1) AS runbooks_total,
                (SELECT count(*) FROM collections WHERE tenant_id = $1 AND status = 'active')
                  AS collections_active,
                (SELECT count(*) FROM sessions WHERE tenant_id = $1 AND state = 'open')
                  AS sessions_open,
                (SELECT count(*) FROM access_tokens
                  WHERE tenant_id = $1 AND revoked_at IS NULL AND expires_at > now()) AS tokens_active,
                (SELECT count(*) FROM runbook_runs WHERE tenant_id = $1 AND state = 'awaiting_approval')
                  AS runs_awaiting_approval,
                (SELECT count(*) FROM runbook_runs WHERE tenant_id = $1 AND state = 'running')
                  AS runs_running,
                (SELECT count(*) FROM gate_findings
                  WHERE tenant_id = $1 AND severity = 'block'
                    AND recorded_at >= now() - interval '24 hours') AS findings_block_24h,
                (SELECT count(*) FROM collections WHERE tenant_id = $1) AS collections_total",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// Conditions that an operator should look at:
/// - build jobs that ended `failed` in the last 24 hours, which includes an
///   expired final claim failed by the builder (R4);
/// - build attempts still marked `running` whose lease has expired, so no
///   builder is renewing them;
/// - guarded commands whose receipt is still `unresolved`: in progress, or
///   an outcome that was lost and must be inspected before a new key.
#[derive(Debug, Default, Clone, Copy, sqlx::FromRow)]
pub struct AttentionCounts {
    pub build_jobs_failed_24h: i64,
    pub build_attempts_lapsed: i64,
    pub commands_unresolved: i64,
}

pub async fn attention_counts(pool: &PgPool, tenant: &str) -> Result<AttentionCounts> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM index_build_jobs
                  WHERE tenant_id = $1 AND state = 'failed'
                    AND updated_at >= now() - interval '24 hours') AS build_jobs_failed_24h,
                (SELECT count(*) FROM index_build_attempts
                  WHERE tenant_id = $1 AND state = 'running' AND lease_expires_at <= now()) AS build_attempts_lapsed,
                (SELECT count(*) FROM command_receipts
                  WHERE tenant_id = $1 AND state = 'unresolved') AS commands_unresolved",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// The operational facts of one collection that the console shows
/// separately (ClearView U6), read in one round trip. Each is its own
/// column, because none implies another: an active collection may have no
/// active index version, an active version may be served by PostgreSQL or
/// the datastore, and a build may run for either.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct CollectionOps {
    pub collection_id: String,
    /// The active index version row, if one exists.
    pub active_version: Option<String>,
    /// The rollout selector's engine; `None` when the scope has no row, which
    /// means PostgreSQL serves it.
    pub serving_engine: Option<String>,
    /// The artifact in the active version's `serving` binding, if bound.
    pub serving_artifact: Option<String>,
    /// Build jobs for this collection or one of its versions, by state.
    pub builds_running: i64,
    pub builds_pending: i64,
    /// When a source was last bound to the collection, as
    /// `YYYY-MM-DD HH:MM:SS UTC`; `None` when nothing is bound.
    pub last_bound_at: Option<String>,
    /// The inference binding's state (`bound`, `enrolled`, `rolled_back`);
    /// `None` when the collection has no binding.
    pub inference_state: Option<String>,
}

/// [`CollectionOps`] for every collection of the tenant, or for one.
pub async fn collection_ops(
    pool: &PgPool,
    tenant: &str,
    only: Option<&str>,
) -> Result<Vec<CollectionOps>> {
    sqlx::query_as(
        "SELECT c.id AS collection_id, av.id AS active_version, r.serving AS serving_engine,
                    b.artifact_id AS serving_artifact,
                    (SELECT count(*) FROM index_build_jobs j
                      WHERE j.tenant_id = $1 AND j.state = 'running'
                        AND ((j.scope_kind = 'collection' AND j.scope_id = c.id)
                             OR j.index_version_id IN (SELECT v.id FROM index_versions v
                                                        WHERE v.tenant_id = $1
                                                          AND v.collection_id = c.id))) AS builds_running,
                    (SELECT count(*) FROM index_build_jobs j
                      WHERE j.tenant_id = $1 AND j.state = 'pending'
                        AND ((j.scope_kind = 'collection' AND j.scope_id = c.id)
                             OR j.index_version_id IN (SELECT v.id FROM index_versions v
                                                        WHERE v.tenant_id = $1
                                                          AND v.collection_id = c.id))) AS builds_pending,
                    (SELECT to_char(max(s.bound_at) AT TIME ZONE 'UTC',
                                    'YYYY-MM-DD HH24:MI:SS \"UTC\"')
                       FROM collection_sources s
                      WHERE s.tenant_id = $1 AND s.collection_id = c.id) AS last_bound_at,
                    ib.state AS inference_state
               FROM collections c
               LEFT JOIN LATERAL (SELECT v.id FROM index_versions v
                                   WHERE v.tenant_id = $1 AND v.collection_id = c.id
                                     AND v.active
                                   ORDER BY v.built_at DESC LIMIT 1) av ON true
               LEFT JOIN retrieval_rollout r
                      ON r.tenant_id = $1 AND r.scope_kind = 'collection' AND r.scope_id = c.id
               LEFT JOIN index_artifact_bindings b
                      ON b.tenant_id = $1 AND b.index_version_id = av.id AND b.slot = 'serving'
               LEFT JOIN collection_inference_bindings ib
                      ON ib.tenant_id = $1 AND ib.collection_id = c.id
              WHERE c.tenant_id = $1 AND ($2::text IS NULL OR c.id = $2)",
    )
    .bind(tenant)
    .bind(only)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// The last `seconds`, cut into buckets.
#[derive(Clone, Copy)]
pub struct Window {
    pub seconds: i64,
    pub bucket: i64,
}

#[derive(sqlx::FromRow)]
pub struct Traffic {
    pub bucket: String,
    pub requests: i64,
    /// Status 400 to 499.
    pub e4: i64,
    /// Status 500 and above.
    pub e5: i64,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
}

pub async fn traffic(
    pool: &PgPool,
    tenant: &str,
    window: Window,
    plane: Option<&str>,
) -> Result<Vec<Traffic>> {
    sqlx::query_as(
        "SELECT to_char(date_bin(make_interval(secs => $2), created_at, 'epoch'),
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS bucket,
                count(*) AS requests,
                count(*) FILTER (WHERE status >= 400 AND status < 500) AS e4,
                count(*) FILTER (WHERE status >= 500) AS e5,
                percentile_cont(0.5)  WITHIN GROUP (ORDER BY latency_ms)::float8 AS p50,
                percentile_cont(0.95) WITHIN GROUP (ORDER BY latency_ms)::float8 AS p95
           FROM interactions
          WHERE tenant_id = $1
            AND created_at >= now() - make_interval(secs => $3)
            AND ($4::text IS NULL OR plane = $4)
          GROUP BY 1 ORDER BY 1",
    )
    .bind(tenant)
    .bind(window.bucket as f64)
    .bind(window.seconds as f64)
    .bind(plane)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

#[derive(sqlx::FromRow)]
pub struct Route {
    pub route: String,
    pub requests: i64,
    pub error_rate: f64,
    pub avg_ms: Option<f64>,
    pub p95: Option<f64>,
}

/// The routes with the most requests in the seconds before the page began.
///
/// Group by the REST route template (`GET /v1/sessions/{id}`), so calls to
/// different ids are one row. Rows without one keep their literal `method`:
/// those written before migration 0095, gRPC and MCP calls (already bounded
/// by RPC path and tool) and REST requests that matched no route.
pub async fn routes(
    pool: &PgPool,
    tenant: &str,
    seconds: i64,
    rows: Population<'_>,
    after: Option<(i64, &str)>,
) -> Result<Vec<Route>> {
    let include = visible("", "$4", "$5");
    sqlx::query_as(&format!(
        "SELECT coalesce(route_template, method) AS route, count(*) AS requests,
                (count(*) FILTER (WHERE status >= 400))::float8 / count(*)::float8 AS error_rate,
                avg(latency_ms)::float8 AS avg_ms,
                percentile_cont(0.95) WITHIN GROUP (ORDER BY latency_ms)::float8 AS p95
           FROM interactions
          WHERE tenant_id = $1
            AND created_at >= $4::timestamptz - make_interval(secs => $2)
            AND {include}
          GROUP BY route
          HAVING $6::bigint IS NULL OR count(*) < $6
            OR (count(*)=$6 AND coalesce(route_template,method)>$7)
          ORDER BY requests DESC, route LIMIT $3"
    ))
    .bind(tenant)
    .bind(seconds as f64)
    .bind(rows.fetch)
    .bind(rows.at)
    .bind(rows.snapshot)
    .bind(after.map(|k| k.0))
    .bind(after.map(|k| k.1))
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// State, number and mean duration in milliseconds of the runs that began in
/// the last `seconds`.
pub async fn run_states(
    pool: &PgPool,
    tenant: &str,
    seconds: i64,
) -> Result<Vec<(String, i64, Option<f64>)>> {
    sqlx::query_as(
        "SELECT r.state, count(*) AS runs,
                avg(extract(epoch FROM (s.last_update - r.created_at)) * 1000)::float8 AS wall_ms
           FROM runbook_runs r
           LEFT JOIN (SELECT tenant_id, run_id, max(updated_at) AS last_update
                        FROM runbook_steps GROUP BY 1, 2) s
             ON s.tenant_id = r.tenant_id AND s.run_id = r.id
          WHERE r.tenant_id = $1
            AND r.created_at >= now() - make_interval(secs => $2)
          GROUP BY r.state ORDER BY r.state",
    )
    .bind(tenant)
    .bind(seconds as f64)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// State and number of the steps of the same runs.
pub async fn step_states(pool: &PgPool, tenant: &str, seconds: i64) -> Result<Vec<(String, i64)>> {
    sqlx::query_as(
        "SELECT st.state, count(*) AS steps
           FROM runbook_steps st
           JOIN runbook_runs r ON r.tenant_id = st.tenant_id AND r.id = st.run_id
          WHERE st.tenant_id = $1
            AND r.created_at >= now() - make_interval(secs => $2)
          GROUP BY st.state ORDER BY st.state",
    )
    .bind(tenant)
    .bind(seconds as f64)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

#[derive(sqlx::FromRow)]
pub struct SessionActivity {
    pub bucket: String,
    pub opened: i64,
    pub turns: i64,
    /// Different users with a turn.
    pub uids: i64,
}

pub async fn session_activity(
    pool: &PgPool,
    tenant: &str,
    window: Window,
) -> Result<Vec<SessionActivity>> {
    sqlx::query_as(
        "SELECT COALESCE(s.bucket, t.bucket) AS bucket,
                COALESCE(s.opened, 0) AS opened,
                COALESCE(t.turns, 0) AS turns,
                COALESCE(t.uids, 0) AS uids
           FROM (SELECT to_char(date_bin(make_interval(secs => $2), created_at, 'epoch'),
                                'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS bucket,
                        count(*) AS opened
                   FROM sessions
                  WHERE tenant_id = $1
                    AND created_at >= now() - make_interval(secs => $3)
                  GROUP BY 1) s
           FULL OUTER JOIN
                (SELECT to_char(date_bin(make_interval(secs => $2), created_at, 'epoch'),
                                'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS bucket,
                        count(*) AS turns, count(DISTINCT uid) AS uids
                   FROM session_turns
                  WHERE tenant_id = $1
                    AND created_at >= now() - make_interval(secs => $3)
                  GROUP BY 1) t USING (bucket)
          ORDER BY bucket",
    )
    .bind(tenant)
    .bind(window.bucket as f64)
    .bind(window.seconds as f64)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Runs,
    Builds,
    /// Commands and operations whose outcome is not known.
    Unknown,
}

/// Recent work as time, state and number, the newest first, before this time
/// and state.
pub async fn work(
    pool: &PgPool,
    tenant: &str,
    kind: Work,
    at: Option<DateTime<Utc>>,
    key: Option<&str>,
    limit: i64,
) -> Result<Vec<(DateTime<Utc>, String, i64)>> {
    // The inclusive time bound lets a prepared plan seek directly to the
    // cursor. The strict pair comparison then handles ties at that time.
    // Only fixed SELECTs are interpolated. All inputs remain bound.
    let page = |source: &str| {
        format!(
            "SELECT at,label,count(*) FROM ({source}) AS work
             WHERE at <= COALESCE($2::timestamptz,'infinity')
               AND ($2 IS NULL OR (at,label)<($2,$3))
             GROUP BY at,label ORDER BY at DESC,label DESC LIMIT $4"
        )
    };
    let sql = match kind {
        Work::Runs => page(
            "SELECT created_at AS at,
                    CASE WHEN state IN ('running','awaiting_approval','done','failed')
                         THEN state ELSE 'unknown' END AS label
             FROM runbook_runs WHERE tenant_id=$1",
        ),
        Work::Builds => page(
            "SELECT updated_at AS at,
                    CASE WHEN state IN ('pending','running','succeeded','failed','cancelled','superseded')
                         THEN state ELSE 'unknown' END AS label
             FROM index_build_jobs WHERE tenant_id=$1",
        ),
        Work::Unknown => {
            // The two labels are disjoint. No group past the first page of
            // either input can reach the merged page. Count ties before LIMIT.
            let commands = page(
                "SELECT created_at AS at,'unresolved' AS label
                 FROM command_receipts WHERE tenant_id=$1 AND state='unresolved'",
            );
            let operations = page(
                "SELECT created_at AS at,'unknown' AS label
                 FROM mcp_operations WHERE tenant_id=$1
                 AND (state='unknown' OR (state='pending' AND deadline_at<=now()))",
            );
            format!("({commands}) UNION ALL ({operations}) ORDER BY at DESC,label DESC LIMIT $4")
        }
    };
    sqlx::query_as(&sql)
        .bind(tenant)
        .bind(at)
        .bind(key)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(storage_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::own_database::Database;

    /// The plan of a statement that Server sends, without sequential reads, so
    /// that an empty table shows which index the statement can use.
    async fn plan(pool: &PgPool, sql: &str, binds: usize) -> Vec<String> {
        let mut db = pool.acquire().await.unwrap();
        sqlx::query("SET enable_seqscan = off")
            .execute(&mut *db)
            .await
            .unwrap();
        let sql = format!("EXPLAIN (COSTS OFF) {sql}");
        let query = sqlx::query_scalar(&sql).bind("tenant");
        let query = match binds {
            12 => query
                .bind(None::<&str>)
                .bind(None::<&str>)
                .bind(None::<&str>)
                .bind(None::<DateTime<Utc>>)
                .bind(None::<DateTime<Utc>>)
                .bind(51i64)
                .bind(None::<DateTime<Utc>>)
                .bind(false)
                .bind(None::<DateTime<Utc>>)
                .bind(None::<&str>)
                .bind(true),
            _ => query
                .bind(51i64)
                .bind(None::<DateTime<Utc>>)
                .bind(0i64)
                .bind(51i64),
        };
        let plan: Vec<String> = query.fetch_all(&mut *db).await.unwrap();
        sqlx::query("RESET enable_seqscan")
            .execute(&mut *db)
            .await
            .unwrap();
        plan
    }

    fn sorts_by_text(plan: &[String]) -> bool {
        plan.iter()
            .any(|line| line.contains("Sort Key") && line.contains("_at)::text"))
    }

    #[tokio::test]
    async fn the_audit_page_reads_in_the_order_of_the_time_index() {
        let Some((db, store)) = Database::create().await else {
            return;
        };
        let plan = plan(store.pool(), INTERACTIONS_SQL, 12).await;
        let text = plan.join("\n");
        assert!(!sorts_by_text(&plan), "{text}");
        assert!(
            plan.iter().any(|line| line.contains("Index")
                && (line.contains("created_at_idx") || line.contains("tenant_created"))),
            "{text}"
        );
        db.drop(store).await;
    }

    #[tokio::test]
    async fn the_findings_page_reads_the_newest_of_each_severity_by_its_index() {
        let Some((db, store)) = Database::create().await else {
            return;
        };
        let findings = |severity, rule| Findings { severity, rule };
        for (filter, index, reads) in [
            (findings(None, None), "gate_findings_severity_time", 3),
            (
                findings(Some(Severity::Warn), None),
                "gate_findings_severity_time",
                1,
            ),
            (
                findings(None, Some(RuleFamily::Gate)),
                "gate_findings_gate_time",
                3,
            ),
            (
                findings(None, Some(RuleFamily::Matrix)),
                "gate_findings_matrix_time",
                3,
            ),
        ] {
            let plan = plan(store.pool(), &filter.page_sql(), 3).await;
            let text = plan.join("\n");
            assert!(!sorts_by_text(&plan), "{text}");
            assert_eq!(text.matches(index).count(), reads, "{text}");
        }
        db.drop(store).await;
    }

    /// Findings of every severity and of both rules, several at each time.
    #[tokio::test]
    async fn a_findings_page_in_parts_is_the_page_of_the_plain_statement() {
        let Some((db, store)) = Database::create().await else {
            return;
        };
        let pool = store.pool();
        sqlx::query(
            "INSERT INTO gate_findings (tenant_id, version_id, seq, rule_id, severity, message, recorded_at)
             SELECT 'parts', 'v' || n % 4, n % 11,
                    CASE n % 5 WHEN 0 THEN 'matrix.r' WHEN 1 THEN 'plain.r' ELSE 'gate.r' END,
                    (ARRAY['info', 'warn', 'block'])[1 + n % 3], 'm' || n % 7,
                    timestamptz '2027-01-01' + (n / 6) * interval '1 second'
               FROM generate_series(1, 300) AS n",
        )
        .execute(pool)
        .await
        .unwrap();
        let until: DateTime<Utc> = "2027-01-01T00:00:30Z".parse().unwrap();
        for severity in [
            None,
            Some(Severity::Info),
            Some(Severity::Warn),
            Some(Severity::Block),
        ] {
            for rule in [None, Some(RuleFamily::Gate), Some(RuleFamily::Matrix)] {
                for (until, skip) in [(None, 0i64), (Some(until), 4)] {
                    let page = Findings { severity, rule }
                        .page(pool, "parts", until, skip, 40)
                        .await
                        .unwrap();
                    let plain: Vec<(String, i64, String, String)> = sqlx::query_as(
                        "SELECT version_id, seq, severity, message FROM gate_findings
                          WHERE tenant_id = 'parts' AND ($1::text IS NULL OR severity = $1)
                            AND ($2::text IS NULL OR rule_id LIKE $2)
                            AND ($3::timestamptz IS NULL OR recorded_at <= $3)
                          ORDER BY recorded_at DESC, seq DESC, version_id DESC, rule_id DESC,
                                   severity DESC, scope_path DESC NULLS LAST, message DESC
                          LIMIT 40 OFFSET $4",
                    )
                    .bind(severity.map(crate::severity_text))
                    .bind(rule.map(|rule| match rule {
                        RuleFamily::Gate => "gate.%",
                        RuleFamily::Matrix => "matrix.%",
                    }))
                    .bind(until)
                    .bind(skip)
                    .fetch_all(pool)
                    .await
                    .unwrap();
                    let page: Vec<_> = page
                        .into_iter()
                        .map(|f| (f.version_id, f.seq, f.severity, f.message))
                        .collect();
                    assert!(!plain.is_empty());
                    assert_eq!(page, plain, "{severity:?} {rule:?} {skip}");
                }
            }
        }
        db.drop(store).await;
    }

    /// One finding of each rule and severity, all at one time, so that every
    /// page ends between findings of equal time.
    #[tokio::test]
    async fn a_finding_of_each_rule_and_severity_is_on_the_pages_once() {
        let Some((db, store)) = Database::create().await else {
            return;
        };
        let pool = store.pool();
        sqlx::query(
            "INSERT INTO gate_findings (tenant_id, version_id, seq, rule_id, severity, message, recorded_at)
             SELECT 'once', 'v', n, (ARRAY['gate.r', 'matrix.r', 'plain.r'])[1 + (n - 1) / 3],
                    (ARRAY['info', 'warn', 'block'])[1 + (n - 1) % 3], 'm', timestamptz '2027-01-01'
               FROM generate_series(1, 9) AS n",
        )
        .execute(pool)
        .await
        .unwrap();
        let at: DateTime<Utc> = "2027-01-01T00:00:00Z".parse().unwrap();
        // The sequence numbers of the rules and severities in their order.
        let rules = [
            (None, 1..10),
            (Some(RuleFamily::Gate), 1..4),
            (Some(RuleFamily::Matrix), 4..7),
        ];
        let severities = [
            None,
            Some(Severity::Info),
            Some(Severity::Warn),
            Some(Severity::Block),
        ];
        for (rule, seqs) in rules {
            for (nth, severity) in severities.into_iter().enumerate() {
                let filter = Findings { severity, rule };
                let mut shown = Vec::new();
                loop {
                    let skip = shown.len() as i64;
                    let until = (skip > 0).then_some(at);
                    let page = filter.page(pool, "once", until, skip, 2).await.unwrap();
                    if page.is_empty() {
                        break;
                    }
                    shown.extend(page.into_iter().map(|finding| finding.seq));
                }
                let expected: Vec<i64> = seqs
                    .clone()
                    .rev()
                    .filter(|seq| nth == 0 || (seq - 1) % 3 == nth as i64 - 1)
                    .collect();
                assert_eq!(shown, expected, "{severity:?} {rule:?}");
            }
        }
        let far = Findings {
            severity: None,
            rule: None,
        };
        let past = far.page(pool, "once", Some(at), i64::MAX, 2).await.unwrap();
        assert!(past.is_empty());
        db.drop(store).await;
    }

    #[tokio::test]
    async fn the_console_lists_count_their_rows_up_to_a_limit() {
        let Some((db, store)) = Database::create().await else {
            return;
        };
        let pool = store.pool();
        for rows in [
            "INSERT INTO gate_findings (tenant_id, version_id, seq, rule_id, severity, message)
             SELECT 'many', 'v', n, 'gate.r', CASE WHEN n <= 3 THEN 'block' ELSE 'warn' END, 'm'
               FROM generate_series(1, $1) AS n",
            "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level, state)
             SELECT 'many', 'ses-' || n, 'u', 'r@1', 0, CASE WHEN n <= 3 THEN 'closed' ELSE 'open' END
               FROM generate_series(1, $1) AS n",
            "INSERT INTO access_tokens
                 (tenant_id, jti, uid, access_level, scopes, issued_by, expires_at)
             SELECT 'many', 'tok-' || n, CASE WHEN n <= 3 THEN 'few' ELSE 'u' END, 0, '{query}',
                    'op', now() + interval '1 hour'
               FROM generate_series(1, $1) AS n",
        ] {
            sqlx::query(rows)
                .bind(COUNTED + 5)
                .execute(pool)
                .await
                .unwrap();
        }
        let findings = |severity| Findings {
            severity,
            rule: None,
        };
        let total = findings(None).count(pool, "many").await.unwrap();
        assert_eq!(total, COUNTED + 1);
        let few = findings(Some(Severity::Block))
            .count(pool, "many")
            .await
            .unwrap();
        assert_eq!(few, 3);
        let sessions = |state| crate::sessions::count(pool, "many", state);
        assert_eq!(sessions(None).await.unwrap(), COUNTED + 1);
        assert_eq!(sessions(Some("closed")).await.unwrap(), 3);
        let tokens = |uid| crate::access_tokens::Tokens {
            pool,
            tenant: "many",
            uid,
            active: true,
        };
        assert_eq!(tokens(None).count().await.unwrap(), COUNTED + 1);
        assert_eq!(tokens(Some("few")).count().await.unwrap(), 3);
        db.drop(store).await;
    }
}
