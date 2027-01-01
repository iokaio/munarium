// SPDX-License-Identifier: Apache-2.0
//! Continuations carry an exclusive key, never a row number or authority.
//! Validate after the live management check. Include the route and its order
//! in the binding so changes to an ordering invalidate old continuations.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use munarium_core::{KernelError, Result};
use munarium_limits::Limit;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct PageQuery {
    /// Rows requested. Omit to keep this report's existing size.
    pub limit: Option<i64>,
    /// Pass next_cursor from the same report with unchanged filters.
    pub cursor: Option<String>,
    /// Only the report's fixed order is supported.
    pub order: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Position<K> {
    key: K,
    at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot: Option<String>,
}

pub(crate) struct Page<K> {
    scope: [u8; 32],
    pub after: Option<K>,
    pub at: DateTime<Utc>,
    pub size: Option<usize>,
    snapshot: Option<String>,
}

pub(crate) fn invalid() -> KernelError {
    KernelError::InvalidInput("invalid report cursor or changed tenant, filters or order".into())
}

fn contains_nul(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(s) => s.contains('\0'),
        serde_json::Value::Array(values) => values.iter().any(contains_nul),
        serde_json::Value::Object(fields) => fields.values().any(contains_nul),
        _ => false,
    }
}

impl PageQuery {
    pub fn bind<K: DeserializeOwned>(
        &self,
        tenant: &str,
        report: &str,
        order: &str,
        filters: impl Serialize,
        bound: Limit,
        default: Option<u64>,
    ) -> Result<Page<K>> {
        if self.order.as_deref().is_some_and(|value| value != order) {
            return Err(invalid());
        }
        // These two routes accepted out-of-range limits before cursor paging.
        let limit = match (report, self.limit) {
            ("audit" | "endpoints", Some(n)) => {
                Some(crate::limit_notice::adjust(bound, n.into()) as i64)
            }
            (_, Some(n)) => {
                bound.check_signed(n).map_err(KernelError::InvalidInput)?;
                Some(n)
            }
            (_, None) => None,
        };
        let size = limit
            .map(|v| v as usize)
            .or_else(|| default.map(|v| v as usize))
            .or_else(|| self.cursor.as_ref().map(|_| bound.default_value() as usize));
        let scope: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&("reports-v1", tenant, report, order, filters))
                .map_err(|_| invalid())?,
        )
        .into();
        let mut page = Page {
            scope,
            after: None,
            at: Utc::now(),
            size,
            snapshot: None,
        };
        if let Some(raw) = &self.cursor {
            let data = URL_SAFE_NO_PAD.decode(raw).map_err(|_| invalid())?;
            let (check, body) = data.split_at_checked(32).ok_or_else(invalid)?;
            if check != page.checksum(body) {
                return Err(invalid());
            }
            let position: Position<serde_json::Value> =
                serde_json::from_slice(body).map_err(|_| invalid())?;
            // PostgreSQL text cannot contain NUL, even in a well-formed JSON string.
            if contains_nul(&position.key)
                || position.snapshot.as_ref().is_some_and(|s| {
                    s.contains('\0') || !matches!(report, "endpoints" | "usage" | "cost")
                })
            {
                return Err(invalid());
            }
            page.after = Some(serde_json::from_value(position.key).map_err(|_| invalid())?);
            page.at = position.at;
            page.snapshot = position.snapshot;
        }
        Ok(page)
    }
}

impl<K> Page<K> {
    // This checksum detects a damaged or misplaced token. It is public,
    // so queries must still treat every key as untrusted caller input.
    fn checksum(&self, body: &[u8]) -> [u8; 32] {
        Sha256::new()
            .chain_update(self.scope)
            .chain_update(body)
            .finalize()
            .into()
    }

    /// Ranked reports aggregate append-only facts. Hold the set of visible
    /// inserts fixed even if a new event carries an older event time. No
    /// transaction, connection or per-replica cache lives between pages.
    pub async fn population(
        &mut self,
        pool: &sqlx::PgPool,
        token_total: Option<&str>,
    ) -> Result<&str> {
        if self.after.is_none() {
            let (at, snapshot): (DateTime<Utc>, String) =
                sqlx::query_as("SELECT now(), pg_current_snapshot()::text")
                    .fetch_one(pool)
                    .await
                    .map_err(|e| KernelError::Storage(e.to_string()))?;
            self.at = at;
            self.snapshot = Some(snapshot);
        } else {
            // Only parse cursor parameters here. A data error in the report
            // itself must still surface as a storage failure.
            let snapshot = self.snapshot.as_deref().ok_or_else(invalid)?;
            let canonical: bool = sqlx::query_scalar(
                "SELECT $1::text::pg_snapshot::text = $1 AND
                       ($2::text IS NULL OR $2::numeric::text = $2)",
            )
            .bind(snapshot)
            .bind(token_total)
            .fetch_one(pool)
            .await
            .map_err(|e| match e.as_database_error().and_then(|d| d.code()) {
                Some(code) if code.starts_with("22") => invalid(),
                _ => KernelError::Storage(e.to_string()),
            })?;
            if !canonical {
                return Err(invalid());
            }
        }
        self.snapshot.as_deref().ok_or_else(invalid)
    }

    pub fn fetch(&self) -> Option<i64> {
        self.size.map(|n| n as i64 + 1)
    }

    /// Project existing aggregate views (already one row per unique key)
    /// without disturbing totals or splitting nested statistics.
    pub fn project<T>(&self, rows: &mut Vec<T>, key: impl Fn(&T) -> K) -> Result<Option<String>>
    where
        K: Serialize + Ord,
    {
        if self.size.is_none() {
            return Ok(None);
        }
        rows.sort_by_cached_key(&key);
        if let Some(after) = self.after.as_ref() {
            let skip = rows.partition_point(|r| key(r) <= *after);
            rows.drain(..skip);
        }
        self.finish(rows, key)
    }

    pub fn finish<T>(&self, rows: &mut Vec<T>, key: impl FnOnce(&T) -> K) -> Result<Option<String>>
    where
        K: Serialize,
    {
        let Some(n) = self.size.filter(|n| rows.len() > *n) else {
            return Ok(None);
        };
        rows.truncate(n);
        self.encode(key(&rows[n - 1])).map(Some)
    }

    pub fn encode(&self, key: K) -> Result<String>
    where
        K: Serialize,
    {
        let position = Position {
            key,
            at: self.at,
            snapshot: self.snapshot.clone(),
        };
        let body = serde_json::to_vec(&position).map_err(|_| invalid())?;
        let mut token = self.checksum(&body).to_vec();
        token.extend_from_slice(&body);
        Ok(URL_SAFE_NO_PAD.encode(token))
    }
}

/// PostgreSQL retains the original low xmin bits on frozen tuples. Product
/// inserts use now() at transaction start. Older rows predate this page.
/// For recent rows use the current query's epoch, or the preceding epoch
/// if the raw ID is above the low word of the query's upper bound. This
/// assumes fewer than 2^32 transactions per day and no day-long insert.
/// Arguments are fixed SQL fragments. All cursor values are bound separately.
pub(crate) fn visible_sql(raw: &str, created: &str, at: &str, snap: &str, next: &str) -> String {
    format!("(CASE WHEN {created} < {at}::timestamptz - interval '24 hours' THEN TRUE
                WHEN {raw}::text::numeric < 3 THEN TRUE
                ELSE pg_visible_in_snapshot(
                    greatest(2, {next} - mod({next} + 4294967296 - {raw}::text::numeric, 4294967296))::text::xid8,
                    {snap}::text::pg_snapshot)
              END)")
}

/// Cut a list that was read with one row more than `most`. True if it had it.
pub(crate) fn cut<T>(rows: &mut Vec<T>, most: usize) -> bool {
    let more = rows.len() > most;
    rows.truncate(most);
    more
}

pub(crate) fn visible(table: &str, at: &str, snap: &str) -> String {
    visible_sql(
        &format!("{table}xmin"),
        &format!("{table}created_at"),
        at,
        snap,
        "(SELECT pg_snapshot_xmax(pg_current_snapshot())::text::numeric)",
    )
}
