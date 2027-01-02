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

type Window = (Vec<i64>, Option<DateTime<Utc>>, Option<DateTime<Utc>>);

// The catalog returns newest first. Adjacent copies can have different
// digests but still require the same query. Never read through an unowned
// gap or change the generation predicate on either side of a boundary.
fn merge_adjacent(windows: &mut Vec<Window>) {
    windows.dedup_by(|older, newer| {
        if older.2 != newer.1 || older.0 != newer.0 {
            return false;
        }
        newer.1 = older.1;
        true
    });
}

// Compute the gaps once from the small transfer catalog. A site that
// transferred years of data must not walk those rows looking for one page.
async fn read(
    tx: &mut Snapshot,
    site: Uuid,
    filter: &Filter<'_>,
    after: Option<&Key>,
    limit: i64,
) -> sqlx::Result<Vec<Entry>> {
    let mut windows: Vec<Window> = sqlx::query_as(
        "WITH bounds AS (
            SELECT coalesce($2::timestamptz,'-infinity') AS lo,
                   coalesce($3::timestamptz,'infinity') AS hi
         ), edges AS (
            SELECT lo AS at FROM bounds UNION SELECT hi FROM bounds
            UNION SELECT lower_at FROM audit_copies,bounds
                  WHERE transferred AND lower_at>lo AND lower_at<hi
            UNION SELECT upper_at FROM audit_copies,bounds
                  WHERE transferred AND upper_at>lo AND upper_at<hi
         ), spans AS (
            SELECT at AS lo,lead(at) OVER (ORDER BY at) AS hi FROM edges
         )
         SELECT array_agg(g.generation ORDER BY g.generation),
                nullif(lo,'-infinity'), nullif(hi,'infinity')
           FROM spans CROSS JOIN audit_generations g
           LEFT JOIN audit_copies c ON c.generation=g.generation AND c.transferred
                 AND c.lower_at<=lo AND lo<c.upper_at
          WHERE hi IS NOT NULL AND coalesce(c.target_site,g.owner_site)=$1
            AND ($4::timestamptz IS NULL OR lo<=$4)
          GROUP BY lo,hi ORDER BY lo DESC",
    )
    .bind(site)
    .bind(filter.from)
    .bind(filter.until)
    .bind(after.map(|k| k.0))
    .fetch_all(&mut **tx)
    .await?;
    merge_adjacent(&mut windows);
    let mut result: Vec<Entry> = Vec::new();
    for (generations, lo, hi) in windows {
        if result.len() == limit as usize {
            break;
        }
        let rows: Vec<(DateTime<Utc>, String, i64, serde_json::Value)> = sqlx::query_as(PAGE_SQL)
            .bind(filter.tenant)
            .bind(filter.uid)
            .bind(filter.session)
            .bind(filter.runbook)
            .bind(lo)
            .bind(hi)
            .bind(filter.errors_only)
            .bind(filter.bodies)
            .bind(after.map(|k| k.0))
            .bind(after.map(|k| &k.1))
            .bind(generations)
            .bind(limit - result.len() as i64)
            .persistent(crate::session::named())
            .fetch_all(&mut **tx)
            .await?;
        result.extend(rows.into_iter().map(|(at, id, generation, data)| Entry {
            key: (at, id),
            generation,
            site,
            data,
        }));

        if result.windows(2).any(|r| r[0].key == r[1].key) {
            return Err(unavailable());
        }
    }
    Ok(result)
}

// Each arm applies the keyset bound before the union. The final merge
// sees at most one page of admissions and one page of results.
const PAGE_SQL: &str = r#"
  SELECT e.created_at,e.id,e.audit_generation,
         to_jsonb(e) - array_remove(ARRAY[CASE WHEN e.request IS NULL THEN 'request' END,
                                        CASE WHEN e.response IS NULL THEN 'response' END],NULL)
    FROM (
    (SELECT audit_generation,id,uid,session_id,request_id,plane,method,runbook_ref,token_jti,
            status,latency_ms,created_at,
            CASE WHEN $8 THEN request END AS request,
            CASE WHEN $8 THEN response END AS response,
            CASE WHEN $8 THEN body_links END AS body_links
       FROM interactions
      WHERE tenant_id=$1 AND audit_generation=ANY($11)
        AND ($2::text IS NULL OR uid=$2)
        AND ($3::text IS NULL OR session_id=$3)
        AND ($4::text IS NULL OR runbook_ref=$4)
        AND created_at>=coalesce($5::timestamptz,'-infinity')
        AND created_at<coalesce($6::timestamptz,'infinity')
        AND (NOT $7 OR status>=400)
        AND ($9::timestamptz IS NULL OR (created_at,id COLLATE "C")<($9,$10))
      ORDER BY created_at DESC,id COLLATE "C" DESC LIMIT $12)
    UNION ALL
    (SELECT audit_generation,id,uid,NULL,request_id,plane,method,NULL,NULL,NULL,NULL,created_at,NULL,NULL,NULL
       FROM interaction_admissions
      WHERE tenant_id=$1 AND audit_generation=ANY($11)
        AND ($2::text IS NULL OR uid=$2) AND $3 IS NULL AND $4 IS NULL AND NOT $7
        AND created_at>=coalesce($5::timestamptz,'-infinity')
        AND created_at<coalesce($6::timestamptz,'infinity')
        AND ($9::timestamptz IS NULL OR (created_at,id COLLATE "C")<($9,$10))
      ORDER BY created_at DESC,id COLLATE "C" DESC LIMIT $12)
   ) e ORDER BY e.created_at DESC,e.id COLLATE "C" DESC LIMIT $12"#;

/// Publish one verified interval under the generation lock. No second
/// transfer can pass the overlap check before this transaction commits.
/// The same manifest must be published on both sites before readers proceed.
pub async fn transfer(
    pool: &PgPool,
    generation: i64,
    lower: DateTime<Utc>,
    manifest: Uuid,
) -> sqlx::Result<()> {
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await?;
    sqlx::query(
        "SELECT generation FROM audit_generations WHERE generation=$1 AND sealed FOR UPDATE",
    )
    .bind(generation)
    .fetch_one(&mut *tx)
    .await?;
    let changed = sqlx::query(
        "UPDATE audit_copies c SET transferred=true
          WHERE c.generation=$1 AND c.lower_at=$2 AND c.verified
            AND EXISTS(SELECT FROM audit_site WHERE c.target_site IN (work_site,audit_site))
            AND NOT EXISTS(SELECT FROM audit_copies x WHERE x.generation=c.generation
                 AND x.transferred AND x.lower_at<>c.lower_at
                 AND x.lower_at<c.upper_at AND c.lower_at<x.upper_at)",
    )
    .bind(generation)
    .bind(lower)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(unavailable());
    }
    sqlx::query("UPDATE audit_site SET manifest=$1")
        .bind(manifest)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

pub struct Reader {
    work: Snapshot,
    audit: Snapshot,
    pub coverage: Coverage,
}

impl Pair {
    pub async fn reader(&self) -> sqlx::Result<Reader> {
        let (mut w, mut a) = tokio::try_join!(snapshot(&self.work), snapshot(&self.audit))?;
        let (coverage, other) = tokio::try_join!(identify(&mut w, true), identify(&mut a, false))?;
        if coverage != other {
            return Err(unavailable());
        }
        same_owners(&mut w, &mut a).await?;

        Ok(Reader {
            work: w,
            audit: a,
            coverage,
        })
    }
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

        let mut reader = self.reader().await?;
        if manifest.is_some_and(|m| m != reader.coverage.manifest) {
            return Err(unavailable());
        }
        let rows = reader.next(filter, after, count).await?;
        let coverage = reader.finish().await?;
        Ok((coverage, rows))
    }
}
impl Reader {
    pub async fn finish(self) -> sqlx::Result<Coverage> {
        tokio::try_join!(self.work.commit(), self.audit.commit())?;
        Ok(self.coverage)
    }
    pub async fn next(
        &mut self,
        filter: &Filter<'_>,
        after: Option<&Key>,
        count: usize,
    ) -> sqlx::Result<Vec<Entry>> {
        if count == 0 {
            return Err(unavailable());
        }
        let limit = i64::try_from(count).map_err(|_| unavailable())?;
        if matches!((filter.from,filter.until),(Some(x),Some(y)) if x>=y) {
            return Ok(Vec::new());
        }
        let (mut rows, more) = tokio::try_join!(
            read(&mut self.work, self.coverage.work, filter, after, limit),
            read(&mut self.audit, self.coverage.audit, filter, after, limit)
        )?;

        rows.extend(more);
        rows.sort_unstable_by(|x, y| y.key.cmp(&x.key));
        // A retained duplicate is filtered by ownership in SQL. Two live
        // owners of an identical cursor key would skip data on continuation.
        if rows.windows(2).any(|r| r[0].key == r[1].key) {
            return Err(unavailable());
        }
        rows.truncate(count);
        Ok(rows)
    }
}
