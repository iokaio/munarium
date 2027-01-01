// SPDX-License-Identifier: Apache-2.0
//! Whole-table MCP evidence read measurement (1.7.0-B5 UX13).
//!
//! Counts whole-table reads by the single-token, single-table coverage
//! criterion: a `(tenant_id, token_jti, evidence_id)` group counts at most
//! once when its MCP `get_evidence` row pages within the reply limit cover `[0, total)`
//! with a consistent non-negative verified row total (`row_from == 0` for an
//! empty table of 0 rows). Reports totals, row-size classes and unlinked
//! allowed row accesses only, never credentials, token ids, evidence ids or
//! row content.

use crate::state::AppState;
use munarium_core::KernelError;
use sqlx::{Acquire as _, PgConnection, PgPool, Row as _};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, Semaphore};
use tokio::time::{sleep, timeout, Instant};
use tokio_stream::StreamExt as _;

/// The seven bounded row-count size classes reported on
/// `/admin/mcp/whole-table-reads`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum TableSizeClass {
    Zero,
    UpTo100,
    UpTo1_000,
    UpTo10_000,
    UpTo100_000,
    UpTo1_000_000,
    Over1_000_000,
}

impl TableSizeClass {
    pub(crate) const ALL: [Self; 7] = [
        Self::Zero,
        Self::UpTo100,
        Self::UpTo1_000,
        Self::UpTo10_000,
        Self::UpTo100_000,
        Self::UpTo1_000_000,
        Self::Over1_000_000,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::UpTo100 => "1-100",
            Self::UpTo1_000 => "101-1,000",
            Self::UpTo10_000 => "1,001-10,000",
            Self::UpTo100_000 => "10,001-100,000",
            Self::UpTo1_000_000 => "100,001-1,000,000",
            Self::Over1_000_000 => "over 1,000,000",
        }
    }

    pub(crate) fn of_rows(rows: i64) -> Option<Self> {
        match rows {
            ..0 => None,
            0 => Some(Self::Zero),
            1..=100 => Some(Self::UpTo100),
            101..=1_000 => Some(Self::UpTo1_000),
            1_001..=10_000 => Some(Self::UpTo10_000),
            10_001..=100_000 => Some(Self::UpTo100_000),
            100_001..=1_000_000 => Some(Self::UpTo1_000_000),
            _ => Some(Self::Over1_000_000),
        }
    }
}

/// One recorded evidence access paired with its linked MCP invocation fields
/// (when linked) and artifact kind. Carries no credentials or row values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EvidenceReadObservation {
    pub(crate) tenant_id: String,
    pub(crate) evidence_id: String,
    pub(crate) artifact_kind: String,
    pub(crate) access_uid: String,
    pub(crate) access_kind: String,
    pub(crate) access_outcome: String,
    pub(crate) row_from: Option<i64>,
    pub(crate) row_limit: Option<i64>,
    pub(crate) mcp_invocation_id: Option<String>,
    pub(crate) invocation_tenant_id: Option<String>,
    pub(crate) invocation_uid: Option<String>,
    pub(crate) token_jti: Option<String>,
    pub(crate) tool: Option<String>,
    pub(crate) invocation_outcome: Option<String>,
    pub(crate) table_rows: Option<i64>,
}

/// Aggregate whole-table read totals for one tenant.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WholeTableReadSummary {
    pub(crate) total: u64,
    pub(crate) by_size: [u64; 7],
    /// Allowed `rows` accesses with no recorded MCP call: native REST or
    /// gRPC reads, rows from before migration 0105 or from an older replica,
    /// and linked reads whose `mcp_invocations` row was deleted.
    pub(crate) unlinked_row_reads: u64,
}

impl WholeTableReadSummary {
    pub(crate) fn count_for(&self, class: TableSizeClass) -> u64 {
        self.by_size[class as usize]
    }
}

/// Pages within the reply limit for one token and table, folded in page order.
struct PageGroup {
    token_jti: String,
    evidence_id: String,
    table_rows: i64,
    /// End of the unbroken range from row 0; `None` until a page starts there.
    covered: Option<i64>,
    consistent: bool,
}

/// Folds observations into the totals with memory for one group at a time.
///
/// Observations must arrive with equal `(token_jti, evidence_id)` adjacent and
/// `row_from` ascending within them. Every eligibility rule is applied here,
/// so the caller only supplies the order.
pub(crate) struct WholeTableReads {
    tenant_id: String,
    summary: WholeTableReadSummary,
    group: Option<PageGroup>,
}

impl WholeTableReads {
    pub(crate) fn new(tenant_id: &str) -> Self {
        Self {
            tenant_id: tenant_id.to_string(),
            summary: WholeTableReadSummary::default(),
            group: None,
        }
    }

    pub(crate) fn observe(&mut self, o: &EvidenceReadObservation) {
        if o.tenant_id != self.tenant_id || o.access_kind != "rows" || o.access_outcome != "ok" {
            return;
        }
        if o.mcp_invocation_id.is_none() || o.invocation_tenant_id.is_none() {
            self.summary.unlinked_row_reads += 1;
            return;
        }
        let Some((token_jti, from, limit, table_rows)) = delivered_page(o) else {
            return;
        };
        let same_group = self
            .group
            .as_ref()
            .is_some_and(|g| g.token_jti == token_jti && g.evidence_id == o.evidence_id);
        if !same_group {
            self.close_group();
        }
        let group = self.group.get_or_insert_with(|| PageGroup {
            token_jti: token_jti.to_string(),
            evidence_id: o.evidence_id.clone(),
            table_rows,
            covered: None,
            consistent: true,
        });
        group.consistent &= group.table_rows == table_rows;
        // A page that starts past the covered range leaves a gap, and no later
        // page can fill it because starts only increase.
        if from <= group.covered.unwrap_or(0) {
            let end = from.saturating_add(limit).min(table_rows);
            group.covered = Some(group.covered.unwrap_or(0).max(end));
        }
    }

    pub(crate) fn finish(mut self) -> WholeTableReadSummary {
        self.close_group();
        self.summary
    }

    fn close_group(&mut self) {
        let Some(group) = self.group.take() else {
            return;
        };
        let complete = group.consistent && group.covered.is_some_and(|c| c >= group.table_rows);
        if let (true, Some(class)) = (complete, TableSizeClass::of_rows(group.table_rows)) {
            self.summary.total += 1;
            self.summary.by_size[class as usize] += 1;
        }
    }
}

/// The `(token, row_from, row_limit, table_rows)` of a table page that fit
/// the final MCP reply, or `None` for any other read.
fn delivered_page(o: &EvidenceReadObservation) -> Option<(&str, i64, i64, i64)> {
    let token_jti = o.token_jti.as_deref().filter(|jti| !jti.is_empty())?;
    let from = o.row_from.filter(|from| *from >= 0)?;
    let limit = o.row_limit.filter(|limit| *limit > 0)?;
    let table_rows = o.table_rows.filter(|rows| *rows >= 0)?;
    let delivered = o.artifact_kind == "table"
        && o.invocation_tenant_id.as_deref() == Some(o.tenant_id.as_str())
        && o.invocation_uid.as_deref() == Some(o.access_uid.as_str())
        && o.tool.as_deref() == Some("get_evidence")
        && o.invocation_outcome.as_deref() == Some("completed");
    delivered.then_some((token_jti, from, limit, table_rows))
}

/// How long a request waits for the place of another totals query. A page that
/// is reloaded gives up its first request at the same moment, so a short wait
/// lets that query end first. A waiting request holds no database connection.
const PLACE_WAIT: Duration = Duration::from_millis(250);
/// How long a totals query, or the request to stop one, waits for a connection
/// from the shared pool.
const CONNECTION_WAIT: Duration = Duration::from_secs(2);
/// Server's own limit follows the database's `statement_timeout` by this much,
/// so normally the database ends the query. It is still needed because
/// PostgreSQL times the planning and the execution of a query separately.
const DATABASE_FIRST: Duration = Duration::from_millis(500);
/// How long a query that should have ended may stay silent before Server closes
/// its connection.
const SILENCE: Duration = Duration::from_secs(5);

const TOTALS_OUTCOMES: &str = "munarium_mcp_whole_table_totals_total";

/// Bounds the exact totals query, which reads a tenant's whole access history
/// on the connection pool that every other request shares.
pub(crate) struct TotalsLimit {
    /// One query at a time in this process. `MUNARIUM_DB_MAX_CONNS` may be as
    /// low as 2, so a second query could take the last connection.
    place: Arc<Semaphore>,
    pub(crate) time_limit: Duration,
}

impl TotalsLimit {
    pub(crate) fn new(time_limit: Duration) -> Self {
        Self {
            place: Arc::new(Semaphore::new(
                munarium_limits::Limit::WholeTableQueries.max() as usize,
            )),
            time_limit,
        }
    }
}

/// Why a request got no exact totals.
#[derive(Debug)]
pub(crate) enum NoTotals {
    /// Another totals query runs in this process.
    Busy,
    /// Every connection of the shared pool stayed in use.
    NoConnection,
    /// The database or Server stopped the query at its time limit, or an
    /// administrator cancelled it in the database.
    TimeLimit,
    /// The request ended before its query did.
    CallerLeft,
    Failed(KernelError),
}

impl NoTotals {
    fn failed(e: sqlx::Error) -> Self {
        Self::Failed(KernelError::Storage(e.to_string()))
    }

    fn outcome(&self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::NoConnection => "no-connection",
            Self::TimeLimit => "timeout",
            Self::CallerLeft => "abandoned",
            Self::Failed(_) => "failed",
        }
    }
}

/// Computes one tenant's exact totals, or says why there are none.
///
/// The query runs in its own task, which owns the place and the connection. A
/// request that ends early drops `asking`; the task then stops its query. The
/// place is free again only after the connection is idle or closed. Tying it
/// to the request instead would free the place while PostgreSQL still works on
/// the query, and repeated reloads could then take every connection.
pub(crate) async fn exact_totals(
    state: &AppState,
    tenant: &str,
) -> Result<WholeTableReadSummary, NoTotals> {
    let pool = crate::runbooks_api::pool(state)
        .map_err(NoTotals::Failed)?
        .clone();
    let limit = &state.mcp.totals;
    let time_limit = limit.time_limit;
    let metrics = state.metrics.clone();
    let place = match timeout(
        PLACE_WAIT,
        crate::waits::EVIDENCE.permit(limit.place.clone()),
    )
    .await
    {
        Ok(Ok(place)) => place,
        _ => {
            record(&metrics, tenant, Err(&NoTotals::Busy), PLACE_WAIT);
            return Err(NoTotals::Busy);
        }
    };
    let (asking, mut left) = oneshot::channel::<()>();
    let tenant = tenant.to_string();
    let query = tokio::spawn(async move {
        let _place = place;
        let started = Instant::now();
        let result = read_within_limit(&pool, &tenant, time_limit, &mut left).await;
        record(&metrics, &tenant, result.as_ref(), started.elapsed());
        result
    });
    let result = query.await;
    drop(asking);
    result.unwrap_or_else(|e| {
        Err(NoTotals::Failed(KernelError::Storage(format!(
            "the totals query stopped: {e}"
        ))))
    })
}

/// Counts every outcome, and logs those that gave no totals.
fn record(
    metrics: &crate::metrics::Metrics,
    tenant: &str,
    result: Result<&WholeTableReadSummary, &NoTotals>,
    elapsed: Duration,
) {
    let outcome = result.map_or_else(NoTotals::outcome, |_| "completed");
    metrics.inc(
        TOTALS_OUTCOMES,
        crate::metrics::labels(&[("outcome", outcome)]),
    );
    let elapsed_ms = elapsed.as_millis() as u64;
    match result {
        Ok(_) => {}
        Err(NoTotals::Failed(error)) => {
            tracing::warn!(outcome, tenant, elapsed_ms, %error, "no exact whole-table totals")
        }
        Err(_) => tracing::warn!(outcome, tenant, elapsed_ms, "no exact whole-table totals"),
    }
}

/// Runs the query on one pooled connection. On return that connection is idle
/// in the pool again, or closed.
async fn read_within_limit(
    pool: &PgPool,
    tenant: &str,
    time_limit: Duration,
    left: &mut oneshot::Receiver<()>,
) -> Result<WholeTableReadSummary, NoTotals> {
    let mut conn = tokio::select! {
        conn = timeout(CONNECTION_WAIT, crate::waits::DATABASE.checkout(pool)) => match conn {
            Ok(conn) => conn.map_err(NoTotals::failed)?,
            Err(_) => return Err(NoTotals::NoConnection),
        },
        _ = &mut *left => return Err(NoTotals::CallerLeft),
    };
    let read = read_in_transaction(pool, &mut conn, tenant, time_limit, left);
    let lost = match timeout(time_limit + DATABASE_FIRST + SILENCE, read).await {
        Ok(Ok(result)) => return result,
        Ok(Err(e)) => NoTotals::failed(e),
        Err(_) => NoTotals::TimeLimit,
    };
    // The connection did not come back to a known state. Close it here: the
    // pool would first wait for the query to end.
    drop(conn.detach());
    Err(lost)
}

/// The outer error means that the connection is not usable any more.
async fn read_in_transaction(
    pool: &PgPool,
    conn: &mut PgConnection,
    tenant: &str,
    time_limit: Duration,
    left: &mut oneshot::Receiver<()>,
) -> Result<Result<WholeTableReadSummary, NoTotals>, sqlx::Error> {
    let mut tx = conn.begin().await?;
    // The limit ends with this transaction, so it cannot stay on the pooled
    // connection. A stricter limit of the database or its role is kept.
    let (backend, _): (i32, String) = sqlx::query_as(
        "SELECT pg_backend_pid(),
                set_config('statement_timeout',
                           LEAST(NULLIF(setting::bigint, 0), $1)::text, true)
           FROM pg_settings WHERE name = 'statement_timeout'",
    )
    .bind(time_limit.as_millis() as i64)
    .fetch_one(&mut *tx)
    .await?;
    let result = {
        let mut query = std::pin::pin!(read_history(&mut tx, tenant));
        let mut overdue = std::pin::pin!(sleep(time_limit + DATABASE_FIRST));
        let mut stopped = None;
        loop {
            let reason = tokio::select! {
                biased;
                result = &mut query => break match (result, stopped) {
                    (_, Some(NoTotals::CallerLeft)) => Err(NoTotals::CallerLeft),
                    (Ok(summary), _) => Ok(summary),
                    (Err(e), _) if was_stopped(&e) => Err(NoTotals::TimeLimit),
                    (Err(e), _) => Err(NoTotals::failed(e)),
                },
                _ = &mut *left, if stopped.is_none() => NoTotals::CallerLeft,
                () = &mut overdue, if stopped.is_none() => NoTotals::TimeLimit,
            };
            stopped = Some(reason);
            stop_query(pool, backend).await;
        }
    };
    tx.rollback().await?;
    Ok(result)
}

/// SQLSTATE 57014, `query_canceled`: the time limit or a cancel request.
fn was_stopped(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .is_some_and(|e| e.code().as_deref() == Some("57014"))
}

/// Asks PostgreSQL to end the query of `backend`. The caller still owns that
/// connection, so no other work can be running on it. Without a free
/// connection for the request, the query ends at its time limit.
async fn stop_query(pool: &PgPool, backend: i32) {
    let cancel = sqlx::query("SELECT pg_cancel_backend($1)")
        .bind(backend)
        .execute(pool);
    if !matches!(timeout(CONNECTION_WAIT, cancel).await, Ok(Ok(_))) {
        tracing::warn!("could not stop a totals query early; its time limit ends it");
    }
}

/// Stream one tenant's recorded `rows` accesses joined with their optional MCP
/// invocation and artifact metadata into [`WholeTableReads`], holding at most
/// one `(token_jti, evidence_id)` group in memory at a time.
async fn read_history(
    conn: &mut PgConnection,
    tenant: &str,
) -> Result<WholeTableReadSummary, sqlx::Error> {
    let mut rows = sqlx::query(
        "SELECT a.tenant_id,
                a.evidence_id,
                COALESCE(e.kind, '') AS artifact_kind,
                a.uid AS access_uid,
                a.kind AS access_kind,
                a.outcome AS access_outcome,
                a.row_from,
                a.row_limit,
                a.mcp_invocation_id,
                i.tenant_id AS invocation_tenant_id,
                i.uid AS invocation_uid,
                i.token_jti,
                i.tool,
                i.outcome AS invocation_outcome,
                i.evidence_table_rows
           FROM evidence_access a
           LEFT JOIN mcp_invocations i
             ON i.tenant_id = a.tenant_id
            AND i.invocation_id = a.mcp_invocation_id
           LEFT JOIN evidence_artifacts e
             ON e.tenant_id = a.tenant_id
            AND e.evidence_id = a.evidence_id
          WHERE a.tenant_id = $1
            AND a.kind = 'rows'
            AND a.outcome = 'ok'
          ORDER BY i.token_jti, a.evidence_id, a.row_from",
    )
    .bind(tenant)
    .fetch(conn);

    let mut reads = WholeTableReads::new(tenant);
    while let Some(row) = rows.next().await {
        let row = row?;
        let observation = EvidenceReadObservation {
            tenant_id: row.try_get("tenant_id")?,
            evidence_id: row.try_get("evidence_id")?,
            artifact_kind: row.try_get("artifact_kind")?,
            access_uid: row.try_get("access_uid")?,
            access_kind: row.try_get("access_kind")?,
            access_outcome: row.try_get("access_outcome")?,
            row_from: row.try_get("row_from")?,
            row_limit: row.try_get("row_limit")?,
            mcp_invocation_id: row.try_get("mcp_invocation_id")?,
            invocation_tenant_id: row.try_get("invocation_tenant_id")?,
            invocation_uid: row.try_get("invocation_uid")?,
            token_jti: row.try_get("token_jti")?,
            tool: row.try_get("tool")?,
            invocation_outcome: row.try_get("invocation_outcome")?,
            table_rows: row.try_get("evidence_table_rows")?,
        };
        reads.observe(&observation);
    }
    Ok(reads.finish())
}

/// [`exact_totals`] with any missing result as an error.
#[cfg(test)]
pub(crate) async fn summary_for_tenant(
    state: &AppState,
    tenant: &str,
) -> munarium_core::Result<WholeTableReadSummary> {
    exact_totals(state, tenant).await.map_err(|e| match e {
        NoTotals::Failed(e) => e,
        other => KernelError::Storage(format!("no exact totals: {other:?}")),
    })
}

/// Fold observations given in any order. Observations from other tenants are
/// ignored.
#[cfg(test)]
pub(crate) fn summarize_whole_table_reads(
    tenant_id: &str,
    observations: &[EvidenceReadObservation],
) -> WholeTableReadSummary {
    let mut ordered: Vec<_> = observations.iter().collect();
    ordered.sort_by_key(|o| (&o.token_jti, &o.evidence_id, o.row_from));
    let mut reads = WholeTableReads::new(tenant_id);
    for o in ordered {
        reads.observe(o);
    }
    reads.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linked_page(
        tenant: &str,
        token_jti: &str,
        evidence_id: &str,
        row_from: i64,
        row_limit: i64,
        table_rows: i64,
    ) -> EvidenceReadObservation {
        EvidenceReadObservation {
            tenant_id: tenant.into(),
            evidence_id: evidence_id.into(),
            artifact_kind: "table".into(),
            access_uid: "reader".into(),
            access_kind: "rows".into(),
            access_outcome: "ok".into(),
            row_from: Some(row_from),
            row_limit: Some(row_limit),
            mcp_invocation_id: Some(format!("mci-{token_jti}-{evidence_id}-{row_from}")),
            invocation_tenant_id: Some(tenant.into()),
            invocation_uid: Some("reader".into()),
            token_jti: Some(token_jti.into()),
            tool: Some("get_evidence".into()),
            invocation_outcome: Some("completed".into()),
            table_rows: Some(table_rows),
        }
    }

    fn unlinked_access(
        tenant: &str,
        evidence_id: &str,
        kind: &str,
        outcome: &str,
    ) -> EvidenceReadObservation {
        EvidenceReadObservation {
            tenant_id: tenant.into(),
            evidence_id: evidence_id.into(),
            artifact_kind: "table".into(),
            access_uid: "reader".into(),
            access_kind: kind.into(),
            access_outcome: outcome.into(),
            row_from: (kind == "rows").then_some(0),
            row_limit: (kind == "rows").then_some(100),
            mcp_invocation_id: None,
            invocation_tenant_id: None,
            invocation_uid: None,
            token_jti: None,
            tool: None,
            invocation_outcome: None,
            table_rows: None,
        }
    }

    /// UX13 pure coverage check: exercises all positive whole-table patterns,
    /// all seven row-size classes, unlinked-read accounting, and every negative
    /// exclusion (duplicates, overlaps, gaps, split tokens/tables/tenants,
    /// undelivered/oversized pages, non-table kinds, invalid bounds, and
    /// inconsistent totals).
    #[test]
    fn whole_table_read_coverage_counts_only_complete_single_token_table_reads() {
        let mut obs = vec![
            // --- Positive cases (10 complete whole-table reads for tenant-a) ---

            // 1. Empty table (0 rows) with delivered page at row_from = 0 -> Zero.
            linked_page("tenant-a", "tok-0", "ev-empty", 0, 100, 0),
            // 2. Single-page full read (50 rows, limit 100) -> UpTo100.
            linked_page("tenant-a", "tok-1", "ev-50", 0, 100, 50),
            // 3. Multi-page sequential read (250 rows) -> UpTo1_000.
            linked_page("tenant-a", "tok-2", "ev-250", 0, 100, 250),
            linked_page("tenant-a", "tok-2", "ev-250", 100, 100, 250),
            linked_page("tenant-a", "tok-2", "ev-250", 200, 100, 250),
            // 4. Out-of-order pages (1,500 rows) -> UpTo10_000.
            linked_page("tenant-a", "tok-3", "ev-1500", 1_000, 500, 1_500),
            linked_page("tenant-a", "tok-3", "ev-1500", 0, 500, 1_500),
            linked_page("tenant-a", "tok-3", "ev-1500", 500, 500, 1_500),
            // 5. Overlapping + duplicate pages covering full table (15,000 rows) -> counted ONCE in UpTo100_000.
            linked_page("tenant-a", "tok-4", "ev-15k", 0, 10_000, 15_000),
            linked_page("tenant-a", "tok-4", "ev-15k", 0, 10_000, 15_000),
            linked_page("tenant-a", "tok-4", "ev-15k", 5_000, 10_000, 15_000),
        ];

        // 6. Repeated full reads by the same token on the same table (200,000 rows) -> counted ONCE in UpTo1_000_000.
        for _ in 0..2 {
            obs.push(linked_page(
                "tenant-a", "tok-5", "ev-200k", 0, 100_000, 200_000,
            ));
            obs.push(linked_page(
                "tenant-a", "tok-5", "ev-200k", 100_000, 100_000, 200_000,
            ));
        }

        // 7. Table above 1,000,000 rows -> Over1_000_000.
        obs.push(linked_page(
            "tenant-a",
            "tok-6",
            "ev-over-1m",
            0,
            1_000_000,
            1_000_001,
        ));
        obs.push(linked_page(
            "tenant-a",
            "tok-6",
            "ev-over-1m",
            1_000_000,
            10,
            1_000_001,
        ));

        // 8. Same token reading a second table completely -> UpTo100 (+1).
        obs.push(linked_page("tenant-a", "tok-1", "ev-100", 0, 100, 100));

        // 9. Second token reading an already-read table completely -> UpTo100 (+1).
        obs.push(linked_page("tenant-a", "tok-other", "ev-50", 0, 50, 50));

        // 10. Arithmetic limit: row_limit = i64::MAX and a past-end row_from near i64::MAX -> UpTo100 (+1), no overflow.
        obs.push(linked_page(
            "tenant-a",
            "tok-arith",
            "ev-10",
            0,
            i64::MAX,
            10,
        ));
        obs.push(linked_page(
            "tenant-a",
            "tok-arith",
            "ev-10",
            i64::MAX - 5,
            100,
            10,
        ));

        // --- Negative cases (must contribute 0 to total and by_size) ---

        // N1. Duplicate partial pages (3x [0, 100) on 250-row table).
        for _ in 0..3 {
            obs.push(linked_page("tenant-a", "tok-n1", "ev-n1", 0, 100, 250));
        }

        // N2. Overlapping partial pages ([0, 100) + [50, 150) on 250-row table).
        obs.push(linked_page("tenant-a", "tok-n2", "ev-n2", 0, 100, 250));
        obs.push(linked_page("tenant-a", "tok-n2", "ev-n2", 50, 100, 250));

        // N3. Gap at start ([1, 250) on 250-row table).
        obs.push(linked_page("tenant-a", "tok-n3", "ev-n3", 1, 249, 250));

        // N4. Gap in middle ([0, 100) + [101, 250) on 250-row table).
        obs.push(linked_page("tenant-a", "tok-n4", "ev-n4", 0, 100, 250));
        obs.push(linked_page("tenant-a", "tok-n4", "ev-n4", 101, 149, 250));

        // N5. Gap at end ([0, 249) on 250-row table).
        obs.push(linked_page("tenant-a", "tok-n5", "ev-n5", 0, 249, 250));

        // N6. Page past the end alone, and past-end page after partial read.
        obs.push(linked_page("tenant-a", "tok-n6a", "ev-n6", 250, 100, 250));
        obs.push(linked_page("tenant-a", "tok-n6b", "ev-n6", 0, 100, 250));
        obs.push(linked_page("tenant-a", "tok-n6b", "ev-n6", 250, 100, 250));

        // N7. Empty table read starting past row 0 (row_from = 1).
        obs.push(linked_page("tenant-a", "tok-n7", "ev-empty", 1, 100, 0));

        // N8. Two tokens splitting one table (same uid).
        obs.push(linked_page(
            "tenant-a",
            "tok-split-1",
            "ev-split",
            0,
            100,
            250,
        ));
        obs.push(linked_page(
            "tenant-a",
            "tok-split-2",
            "ev-split",
            100,
            150,
            250,
        ));

        // N9. Same token splitting across two tables.
        obs.push(linked_page("tenant-a", "tok-n9", "ev-n9a", 0, 100, 250));
        obs.push(linked_page("tenant-a", "tok-n9", "ev-n9b", 100, 150, 250));

        // N10. Other tenant's complete read, plus cross-tenant invocation mismatch.
        obs.push(linked_page("tenant-b", "tok-b", "ev-b", 0, 100, 50));
        let mut cross_tenant_inv = linked_page("tenant-a", "tok-xt", "ev-xt", 0, 100, 50);
        cross_tenant_inv.invocation_tenant_id = Some("tenant-b".into());
        obs.push(cross_tenant_inv);

        // N11. Undelivered / oversized page (table_rows = None).
        let mut oversized = linked_page("tenant-a", "tok-n11", "ev-n11", 0, 100, 50);
        oversized.table_rows = None;
        obs.push(oversized);

        // N12. Manifest-only MCP read.
        let mut manifest = linked_page("tenant-a", "tok-n12", "ev-n12", 0, 100, 50);
        manifest.access_kind = "manifest".into();
        obs.push(manifest);

        // N13. Denied and expired access outcomes.
        for outcome in ["denied", "expired"] {
            let mut denied = linked_page("tenant-a", "tok-n13", "ev-n13", 0, 100, 50);
            denied.access_outcome = outcome.into();
            obs.push(denied);
        }

        // N14. Non-get_evidence tool or non-completed invocation outcome.
        let mut wrong_tool = linked_page("tenant-a", "tok-n14a", "ev-n14", 0, 100, 50);
        wrong_tool.tool = Some("search".into());
        obs.push(wrong_tool);
        let mut refused_inv = linked_page("tenant-a", "tok-n14b", "ev-n14", 0, 100, 50);
        refused_inv.invocation_outcome = Some("refused".into());
        obs.push(refused_inv);

        // N15. Empty token_jti or uid mismatch between access and invocation.
        let mut empty_jti = linked_page("tenant-a", "", "ev-n15a", 0, 100, 50);
        empty_jti.token_jti = Some(String::new());
        obs.push(empty_jti);
        let mut uid_mismatch = linked_page("tenant-a", "tok-n15b", "ev-n15b", 0, 100, 50);
        uid_mismatch.invocation_uid = Some("other-user".into());
        obs.push(uid_mismatch);

        // N16. Non-table artifact kinds (count, observations).
        for kind in ["count", "observations"] {
            let mut non_table =
                linked_page("tenant-a", "tok-n16", &format!("ev-{kind}"), 0, 100, 10);
            non_table.artifact_kind = kind.into();
            obs.push(non_table);
        }

        // N17. Inconsistent table_rows within one (tenant, token, table) group.
        obs.push(linked_page("tenant-a", "tok-n17", "ev-n17", 0, 100, 200));
        obs.push(linked_page("tenant-a", "tok-n17", "ev-n17", 100, 100, 250));

        // N18. Invalid numeric bounds (negative row_from, non-positive row_limit, negative total).
        obs.push(linked_page("tenant-a", "tok-n18a", "ev-n18a", -1, 100, 50));
        obs.push(linked_page("tenant-a", "tok-n18b", "ev-n18b", 0, 0, 50));
        obs.push(linked_page("tenant-a", "tok-n18c", "ev-n18c", 0, -5, 50));
        obs.push(linked_page("tenant-a", "tok-n18d", "ev-n18d", 0, 100, -1));

        // --- Unlinked reads (native REST/gRPC or pre-0105 rows) ---
        // Allowed accesses count even when the artifact is not a table and
        // the request subsequently fails to produce a row page.
        obs.push(unlinked_access("tenant-a", "ev-50", "rows", "ok"));
        obs.push(unlinked_access("tenant-a", "ev-250", "rows", "ok"));
        let mut non_table = unlinked_access("tenant-a", "ev-count", "rows", "ok");
        non_table.artifact_kind = "count".into();
        obs.push(non_table);
        // Manifest, denied, and other-tenant unlinked accesses must not increment unlinked_row_reads.
        obs.push(unlinked_access("tenant-a", "ev-50", "manifest", "ok"));
        obs.push(unlinked_access("tenant-a", "ev-50", "rows", "denied"));
        obs.push(unlinked_access("tenant-b", "ev-b", "rows", "ok"));

        let summary = summarize_whole_table_reads("tenant-a", &obs);
        assert_eq!(
            summary.total, 10,
            "expected 10 complete whole-table reads: {summary:?}"
        );
        assert_eq!(summary.count_for(TableSizeClass::Zero), 1);
        assert_eq!(summary.count_for(TableSizeClass::UpTo100), 4);
        assert_eq!(summary.count_for(TableSizeClass::UpTo1_000), 1);
        assert_eq!(summary.count_for(TableSizeClass::UpTo10_000), 1);
        assert_eq!(summary.count_for(TableSizeClass::UpTo100_000), 1);
        assert_eq!(summary.count_for(TableSizeClass::UpTo1_000_000), 1);
        assert_eq!(summary.count_for(TableSizeClass::Over1_000_000), 1);
        assert_eq!(summary.unlinked_row_reads, 3);

        // Tenant-b sees only its own complete read and its own unlinked row read.
        let tenant_b = summarize_whole_table_reads("tenant-b", &obs);
        assert_eq!(tenant_b.total, 1, "tenant-b summary: {tenant_b:?}");
        assert_eq!(tenant_b.count_for(TableSizeClass::UpTo100), 1);
        assert_eq!(tenant_b.unlinked_row_reads, 1);

        // Exact boundary checks on size-class mapping.
        for (rows, expected) in [
            (-1, None),
            (0, Some(TableSizeClass::Zero)),
            (1, Some(TableSizeClass::UpTo100)),
            (100, Some(TableSizeClass::UpTo100)),
            (101, Some(TableSizeClass::UpTo1_000)),
            (1_000, Some(TableSizeClass::UpTo1_000)),
            (1_001, Some(TableSizeClass::UpTo10_000)),
            (10_000, Some(TableSizeClass::UpTo10_000)),
            (10_001, Some(TableSizeClass::UpTo100_000)),
            (100_000, Some(TableSizeClass::UpTo100_000)),
            (100_001, Some(TableSizeClass::UpTo1_000_000)),
            (1_000_000, Some(TableSizeClass::UpTo1_000_000)),
            (1_000_001, Some(TableSizeClass::Over1_000_000)),
        ] {
            assert_eq!(TableSizeClass::of_rows(rows), expected, "rows={rows}");
        }
    }

    /// UX13: a linked allowed row access whose `mcp_invocations` row was
    /// deleted (LEFT JOIN yields `invocation_tenant_id: None`) must count
    /// under "row accesses with no recorded MCP call", while non-row, non-ok,
    /// other-tenant, and recorded-but-oversized reads must not.
    #[test]
    fn linked_row_read_with_missing_invocation_counts_as_unrecorded_mcp_call() {
        let missing_invocation =
            |tenant: &str, evidence_id: &str, kind: &str, outcome: &str| EvidenceReadObservation {
                tenant_id: tenant.into(),
                evidence_id: evidence_id.into(),
                artifact_kind: "table".into(),
                access_uid: "reader".into(),
                access_kind: kind.into(),
                access_outcome: outcome.into(),
                row_from: (kind == "rows").then_some(0),
                row_limit: (kind == "rows").then_some(100),
                mcp_invocation_id: Some("mci-deleted-by-operator".into()),
                invocation_tenant_id: None,
                invocation_uid: None,
                token_jti: None,
                tool: None,
                invocation_outcome: None,
                table_rows: None,
            };

        let mut oversized_with_recorded_call =
            linked_page("tenant-a", "tok-live", "ev-oversized", 0, 100, 50);
        oversized_with_recorded_call.table_rows = None;

        let obs = vec![
            missing_invocation("tenant-a", "ev-1", "rows", "ok"),
            missing_invocation("tenant-a", "ev-2", "rows", "ok"),
            // Negative guards: must not increment unlinked_row_reads.
            missing_invocation("tenant-a", "ev-1", "manifest", "ok"),
            missing_invocation("tenant-a", "ev-1", "rows", "denied"),
            missing_invocation("tenant-b", "ev-other", "rows", "ok"),
            oversized_with_recorded_call,
        ];

        let summary = summarize_whole_table_reads("tenant-a", &obs);
        assert_eq!(summary.total, 0, "{summary:?}");
        assert_eq!(
            summary.unlinked_row_reads, 2,
            "allowed row accesses with missing mcp_invocations rows must count under unlinked_row_reads: {summary:?}"
        );
    }

    /// UX13: a refused or denied page between delivered pages adds nothing, and
    /// a delivered replacement completes the table once. The rows seen so far are
    /// folded again after each arrival and compared with hand-written totals.
    #[test]
    fn mixed_page_outcomes_complete_each_table_once() {
        let page = |token: &str, table: &str, from: i64, rows: i64| {
            linked_page("tenant-a", token, table, from, 50, rows)
        };
        let without_call = |outcome: &str| {
            let mut access = unlinked_access("tenant-a", "ev-x", "rows", outcome);
            access.row_from = Some(50);
            access.row_limit = Some(50);
            access
        };
        // Synthetic: the row total is kept so only the call outcome excludes it.
        let mut refused = page("A", "ev-x", 50, 150);
        refused.invocation_outcome = Some("refused".into());
        // Synthetic: the call stays completed so only the access outcome excludes it.
        let mut denied = page("A", "ev-x", 50, 150);
        denied.access_outcome = "denied".into();
        let mut missing_invocation = without_call("ok");
        missing_invocation.mcp_invocation_id = Some("mci-deleted".into());

        // (row, total, tables of 1-100 rows, tables of 101-1,000 rows, unlinked)
        let steps = [
            (page("A", "ev-x", 0, 150), 0, 0, 0, 0),
            (page("A", "ev-y", 50, 150), 0, 0, 0, 0),
            (refused, 0, 0, 0, 0),
            (page("A", "ev-x", 100, 150), 0, 0, 0, 0),
            (denied, 0, 0, 0, 0),
            (without_call("denied"), 0, 0, 0, 0),
            // Another token holds the missing page.
            (page("B", "ev-x", 50, 150), 0, 0, 0, 0),
            // Another tenant uses the same token and table names.
            (
                linked_page("tenant-b", "A", "ev-x", 50, 50, 150),
                0,
                0,
                0,
                0,
            ),
            (
                unlinked_access("tenant-b", "ev-x", "rows", "ok"),
                0,
                0,
                0,
                0,
            ),
            (missing_invocation, 0, 0, 0, 1),
            // A native read.
            (without_call("ok"), 0, 0, 0, 2),
            (page("B", "ev-z", 0, 40), 1, 1, 0, 2),
            // The replacement completes ev-x, and duplicates change nothing.
            (page("A", "ev-x", 50, 150), 2, 1, 1, 2),
            (page("A", "ev-x", 50, 150), 2, 1, 1, 2),
            (page("A", "ev-x", 100, 150), 2, 1, 1, 2),
            (page("A", "ev-y", 0, 150), 2, 1, 1, 2),
            (page("A", "ev-y", 100, 150), 3, 1, 2, 2),
        ];

        let mut seen = Vec::new();
        for (index, (row, total, small, medium, unlinked)) in steps.into_iter().enumerate() {
            seen.push(row);
            let expected = WholeTableReadSummary {
                total,
                by_size: [0, small, medium, 0, 0, 0, 0],
                unlinked_row_reads: unlinked,
            };
            assert_eq!(
                summarize_whole_table_reads("tenant-a", &seen),
                expected,
                "step {}",
                index + 1
            );
        }
        assert_eq!(
            summarize_whole_table_reads("tenant-b", &seen),
            WholeTableReadSummary {
                unlinked_row_reads: 1,
                ..Default::default()
            }
        );
    }

    /// UX13: `delivered_page` rejects a refused page, `observe` rejects a denied
    /// one, neither changes the open table, and `finish` counts the last table.
    #[test]
    fn excluded_rows_leave_the_open_group_unchanged() {
        fn covered(reads: &WholeTableReads) -> Option<i64> {
            reads.group.as_ref().and_then(|group| group.covered)
        }
        let page =
            |table: &str, from: i64, rows: i64| linked_page("tenant-a", "A", table, from, 50, rows);

        let mut refused = page("ev-x", 50, 150);
        refused.invocation_outcome = Some("refused".into());
        let mut refused_without_total = refused.clone();
        refused_without_total.table_rows = None;
        let mut denied = page("ev-x", 50, 150);
        denied.access_outcome = "denied".into();
        let other_tenant = linked_page("tenant-b", "A", "ev-x", 50, 50, 150);
        let native = unlinked_access("tenant-a", "ev-x", "rows", "ok");
        let mut missing_invocation = native.clone();
        missing_invocation.mcp_invocation_id = Some("mci-deleted".into());

        assert_eq!(
            delivered_page(&page("ev-x", 50, 150)),
            Some(("A", 50, 50, 150))
        );
        for row in [
            &refused,
            &refused_without_total,
            &missing_invocation,
            &native,
        ] {
            assert_eq!(delivered_page(row), None, "{row:?}");
        }
        // Only `observe` checks the access outcome and the requested tenant.
        for row in [&denied, &other_tenant] {
            assert_eq!(delivered_page(row), Some(("A", 50, 50, 150)), "{row:?}");
        }

        // Each excluded row with the unlinked reads expected after it.
        let excluded = [
            (&refused, 0),
            (&refused_without_total, 0),
            (&denied, 0),
            (&other_tenant, 0),
            (&missing_invocation, 1),
            (&native, 2),
        ];
        let mut replaced = WholeTableReads::new("tenant-a");
        let mut unreplaced = WholeTableReads::new("tenant-a");
        for reads in [&mut replaced, &mut unreplaced] {
            reads.observe(&page("ev-x", 0, 150));
            for (row, unlinked) in excluded {
                reads.observe(row);
                assert_eq!(covered(reads), Some(50), "{row:?}");
                assert_eq!(reads.summary.total, 0, "{row:?}");
                assert_eq!(reads.summary.unlinked_row_reads, unlinked, "{row:?}");
            }
        }

        // The replacement and its duplicate arrive in page order.
        for from in [50, 50, 100] {
            replaced.observe(&page("ev-x", from, 150));
        }
        assert_eq!(covered(&replaced), Some(150));
        assert_eq!(replaced.summary.total, 0);
        // The next table closes ev-x, and `finish` closes ev-z.
        replaced.observe(&page("ev-z", 0, 40));
        assert_eq!(replaced.summary.total, 1);
        assert_eq!(
            replaced.finish(),
            WholeTableReadSummary {
                total: 2,
                by_size: [0, 1, 1, 0, 0, 0, 0],
                unlinked_row_reads: 2,
            }
        );

        // Without the replacement the last page cannot extend the coverage.
        unreplaced.observe(&page("ev-x", 100, 150));
        assert_eq!(covered(&unreplaced), Some(50));
        assert_eq!(
            unreplaced.finish(),
            WholeTableReadSummary {
                unlinked_row_reads: 2,
                ..Default::default()
            }
        );
    }

    /// UX13: when no other table sorts between them, a trailing page from
    /// another token cannot complete the first token's open table.
    #[test]
    fn trailing_page_from_another_token_completes_neither_read() {
        let mut seen = Vec::new();
        for (token, from) in [("A", 0), ("A", 50), ("B", 100)] {
            seen.push(linked_page("tenant-a", token, "ev-y", from, 50, 150));
            assert_eq!(
                summarize_whole_table_reads("tenant-a", &seen),
                WholeTableReadSummary::default(),
                "after ({token}, {from})"
            );
        }
    }
}
