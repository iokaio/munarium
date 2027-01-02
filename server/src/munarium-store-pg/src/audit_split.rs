// SPDX-License-Identifier: Apache-2.0
//! Optional paired audit databases. Ordinary installations never open a pair.
//! Generation zero includes all history written before the first switch.
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub mod receipts;

#[cfg(test)]
mod tests;

pub struct Pair {
    pub work: PgPool,
    pub audit: PgPool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coverage {
    pub installation: Uuid,
    pub epoch: i64,
    pub generation: i64,
    pub work: Uuid,
    pub audit: Uuid,
    pub manifest: Uuid,
    pub writer: Uuid,
}

type Snapshot = Transaction<'static, Postgres>;
fn unavailable() -> sqlx::Error {
    sqlx::Error::Protocol("audit coverage unavailable or changed".into())
}

async fn snapshot(pool: &PgPool) -> sqlx::Result<Snapshot> {
    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
}

async fn identify(tx: &mut Snapshot, work_side: bool) -> sqlx::Result<Coverage> {
    let (installation, epoch, generation, work, audit, manifest, writer) = sqlx::query_as(
        "SELECT installation,epoch,s.generation,work_site,audit_site,manifest,g.writer
         FROM audit_site s JOIN audit_generations g USING (generation)
         WHERE ready AND NOT sealed AND g.writer IN (work_site,audit_site)
           AND site=CASE WHEN $1 THEN work_site ELSE audit_site END
           AND g.owner_site=g.writer
           AND s.generation+1=(SELECT count(*) FROM audit_generations h
                  WHERE h.generation<=s.generation AND h.sealed=(h.generation<s.generation)
                    AND h.writer IN (work_site,audit_site)
                    AND h.owner_site IN (work_site,audit_site))",
    )
    .bind(work_side)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(unavailable)?;
    Ok(Coverage {
        installation,
        epoch,
        generation,
        work,
        audit,
        manifest,
        writer,
    })
}

// Compare authoritative intervals in both pinned snapshots. A matching
// epoch alone cannot prove a transfer reached both sites. Stream the
// catalog in key order, keeping at most one row per site in the reader.
async fn same_owners(work: &mut Snapshot, audit: &mut Snapshot) -> sqlx::Result<()> {
    use tokio_stream::StreamExt;
    type Row = (
        i64,
        Uuid,
        Uuid,
        bool,
        Option<String>,
        Option<String>,
        Option<Uuid>,
        Option<Vec<u8>>,
    );
    const SQL: &str = "SELECT g.generation,g.writer,g.owner_site,g.sealed,
               extract(epoch FROM c.lower_at)::text,extract(epoch FROM c.upper_at)::text,
               c.target_site,c.digest
          FROM audit_generations g LEFT JOIN audit_copies c
            ON c.generation=g.generation AND c.transferred
          ORDER BY g.generation,c.lower_at";
    let mut left = sqlx::query_as::<_, Row>(SQL).fetch(&mut **work);
    let mut right = sqlx::query_as::<_, Row>(SQL).fetch(&mut **audit);
    loop {
        let (l, r) = tokio::join!(left.next(), right.next());
        let (l, r) = (l.transpose()?, r.transpose()?);
        if l != r {
            return Err(unavailable());
        }
        if l.is_none() {
            return Ok(());
        }
    }
}

pub struct Filter<'a> {
    pub tenant: &'a str,
    pub uid: Option<&'a str>,
    pub session: Option<&'a str>,
    pub runbook: Option<&'a str>,
    pub from: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub errors_only: bool,
    pub bodies: bool,
}

pub type Key = (DateTime<Utc>, String);
pub struct Entry {
    pub key: Key,
    pub generation: i64,
    pub site: Uuid,
    pub data: serde_json::Value,
}

async fn read(
    tx: &mut Snapshot,
    site: Uuid,
    filter: &Filter<'_>,
    after: Option<&Key>,
    limit: i64,
) -> sqlx::Result<Vec<Entry>> {
    type Row = (DateTime<Utc>, String, i64, serde_json::Value);
    // Select the authoritative copy before taking the lookahead row.
    // The pending and completed views of a key share a single snapshot.
    let rows: Vec<Row> = sqlx::query_as(
        "WITH events AS (
          SELECT id,uid,session_id,request_id,plane,method,runbook_ref,token_jti,
                 status,latency_ms,created_at,audit_generation,
                 CASE WHEN $8 THEN request END AS request,
                 CASE WHEN $8 THEN response END AS response,
                 CASE WHEN $8 THEN body_links END AS body_links
            FROM interactions WHERE tenant_id=$1
          UNION ALL
          SELECT id,uid,NULL,request_id,plane,method,NULL,NULL,
                 NULL,NULL,created_at,audit_generation,NULL,NULL,NULL
            FROM interaction_admissions WHERE tenant_id=$1
        )
        SELECT e.created_at,e.id,e.audit_generation,to_jsonb(e)
          FROM events e
          JOIN audit_generations g ON g.generation=e.audit_generation
         WHERE ($2::text IS NULL OR e.uid=$2)
           AND ($3::text IS NULL OR e.session_id=$3)
           AND ($4::text IS NULL OR e.runbook_ref=$4)
           AND ($5::timestamptz IS NULL OR e.created_at >= $5)
           AND ($6::timestamptz IS NULL OR e.created_at < $6)
           AND (NOT $7 OR e.status>=400)
           AND ($9::timestamptz IS NULL OR (e.created_at,e.id COLLATE \"C\")<($9,$10))
           AND coalesce((SELECT c.target_site FROM audit_copies c
                     WHERE c.generation=g.generation AND c.transferred
                       AND e.created_at>=c.lower_at AND e.created_at<c.upper_at),
                     g.owner_site)=$11
         ORDER BY e.created_at DESC,e.id COLLATE \"C\" DESC LIMIT $12",
    )
    .bind(filter.tenant)
    .bind(filter.uid)
    .bind(filter.session)
    .bind(filter.runbook)
    .bind(filter.from)
    .bind(filter.until)
    .bind(filter.errors_only)
    .bind(filter.bodies)
    .bind(after.map(|k| k.0))
    .bind(after.map(|k| &k.1))
    .bind(site)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(at, id, generation, data)| Entry {
            key: (at, id),
            generation,
            site,
            data,
        })
        .collect())
}

impl Pair {
    /// A cursor carries the manifest of its first page. A switch between
    /// snapshots invalidates the whole page, even if one side is empty.
    pub async fn page(
        &self,
        filter: &Filter<'_>,
        manifest: Option<Uuid>,
        after: Option<&Key>,
        count: usize,
    ) -> sqlx::Result<(Coverage, Vec<Entry>)> {
        if count == 0 || (after.is_some() && manifest.is_none()) {
            return Err(unavailable());
        }
        let limit = i64::try_from(count).map_err(|_| unavailable())?;
        let (mut w, mut a) = tokio::try_join!(snapshot(&self.work), snapshot(&self.audit))?;
        let (coverage, other) = tokio::try_join!(identify(&mut w, true), identify(&mut a, false))?;
        if coverage != other || manifest.is_some_and(|m| m != coverage.manifest) {
            return Err(unavailable());
        }
        same_owners(&mut w, &mut a).await?;
        let (mut rows, more) = tokio::try_join!(
            read(&mut w, coverage.work, filter, after, limit),
            read(&mut a, coverage.audit, filter, after, limit)
        )?;
        tokio::try_join!(w.commit(), a.commit())?;
        rows.extend(more);
        rows.sort_unstable_by(|x, y| y.key.cmp(&x.key));
        // A retained duplicate is filtered by ownership in SQL. Two live
        // owners of an identical cursor key would skip data on continuation.
        if rows.windows(2).any(|r| r[0].key == r[1].key) {
            return Err(unavailable());
        }
        rows.truncate(count);
        Ok((coverage, rows))
    }
}
