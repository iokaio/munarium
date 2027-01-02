// SPDX-License-Identifier: Apache-2.0
//! The audit events that wait for export, and how far each destination has read
//! them. The functions return the error of the driver: the sender only notes
//! that the database failed, and repeats.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

#[derive(sqlx::FromRow)]
pub struct Event {
    pub writer: i64,
    pub serial: i64,
    pub source: String,
    pub tenant_id: Option<String>,
    pub recorded_at: DateTime<Utc>,
    pub metadata: Option<Value>,
    /// The only destination of this event, or `None` for all.
    pub destination: Option<String>,
}

// A snapshot cannot acquire another committed writer below its xmin.
// Transactions with later commits, including subtransactions, stay on
// the unread side. Rollbacks leave harmless holes in the identity.
const PAGE: &str = "SELECT writer, serial, source, tenant_id, recorded_at,
    CASE WHEN source='interactions' AND (
             SELECT r.lower_at<=e.recorded_at FROM interaction_retirements r
             WHERE r.upper_at>e.recorded_at ORDER BY r.upper_at LIMIT 1
         ) THEN NULL
         WHEN source='interactions' AND metadata->>'plane'='grpc'
         THEN metadata || jsonb_build_object('method',(
            SELECT CASE WHEN octet_length(i.method)<=256 THEN i.method END
            FROM interactions i WHERE i.tenant_id=e.tenant_id AND i.id=e.row_key))
         ELSE metadata END AS metadata, destination
    FROM audit_export_events e
    WHERE (writer,serial) > ($1,$2)
      AND writer < pg_snapshot_xmin(pg_current_snapshot())::text::bigint
    ORDER BY writer,serial LIMIT 128";

/// The next 128 events after a cursor.
pub async fn page(c: &mut PgConnection, cursor: (i64, i64)) -> sqlx::Result<Vec<Event>> {
    sqlx::query_as(PAGE)
        .bind(cursor.0)
        .bind(cursor.1)
        .fetch_all(c)
        .await
}

/// The state of a destination. Its batches are numbered and each names the
/// hash of the one before.
#[derive(sqlx::FromRow)]
pub struct Chain {
    pub definition: String,
    pub first_serial: i64,
    pub rejected: i64,
    pub expired_count: i64,
    pub writer: i64,
    pub serial: i64,
    pub number: i64,
    pub previous: String,
    pub pending: Option<Vec<u8>>,
    pub oldest: Option<DateTime<Utc>>,
    pub last_success: Option<DateTime<Utc>>,
    pub failure: Option<String>,
    pub attempts: i32,
    pub ready: bool,
}

/// Lock a destination until the transaction ends. `None` while another replica
/// has it.
pub async fn lock(c: &mut PgConnection, name: &str) -> sqlx::Result<Option<Chain>> {
    sqlx::query_as(
        "SELECT definition,first_serial,rejected,expired_count,writer,serial,number,previous,pending,oldest,last_success,failure,attempts,
         (retry_at IS NULL OR retry_at <= now()) AS ready
         FROM audit_export_destinations d JOIN audit_export_registrations USING(name)
         WHERE name=$1 FOR UPDATE OF d SKIP LOCKED")
        .bind(name)
        .fetch_optional(c)
        .await
}

/// Record a loss of events that a replica counted. False if the destination is
/// not registered with this definition.
pub async fn add_loss(
    pool: &PgPool,
    name: &str,
    definition: &str,
    metadata: Value,
) -> sqlx::Result<bool> {
    let written = sqlx::query(
        "INSERT INTO audit_export_events(source,destination,metadata)
             SELECT 'capture',name,$3 FROM audit_export_registrations
             WHERE name=$1 AND definition=$2",
    )
    .bind(name)
    .bind(definition)
    .bind(metadata)
    .execute(pool)
    .await?;
    Ok(written.rows_affected() == 1)
}

#[derive(Clone, Copy)]
pub struct Registration<'a> {
    pub name: &'a str,
    /// Only events of these tenants and sources, if given.
    pub tenants: Option<&'a [String]>,
    pub sources: Option<&'a [String]>,
}

/// Registration is part of preparing the first page. The sequence marker
/// only excludes events indexed before this registration. It is never the
/// cursor, since transactions can commit out of sequence.
pub async fn register(
    c: &mut PgConnection,
    dest: Registration<'_>,
    definition: &str,
) -> sqlx::Result<()> {
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM audit_export_registrations WHERE name=$1
            AND (definition<>$2 OR configured_at>clock_timestamp()-interval '1 minute'))",
    )
    .bind(dest.name)
    .bind(definition)
    .fetch_one(&mut *c)
    .await?;
    if current {
        return Ok(());
    }

    // Serialize only actual registrations and refreshes. Read the previous
    // deployment-wide horizon in a fresh statement after winning the lock.
    // Another healthy destination means there was no capture outage.
    sqlx::query("SELECT pg_advisory_xact_lock('audit_export_registrations'::regclass::int,119)")
        .execute(&mut *c)
        .await?;
    let (off, resumed): (Option<DateTime<Utc>>, DateTime<Utc>) = sqlx::query_as(
        "SELECT max(configured_at)+interval '30 days',clock_timestamp()
         FROM audit_export_registrations",
    )
    .fetch_one(&mut *c)
    .await?;
    let changed = sqlx::query(
        "INSERT INTO audit_export_registrations(name,definition,tenants,sources,configured_at)
         VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT(name) DO UPDATE SET configured_at=$5
         WHERE audit_export_registrations.definition=$2
           AND audit_export_registrations.configured_at<=$5-interval '1 minute'",
    )
    .bind(dest.name)
    .bind(definition)
    .bind(dest.tenants)
    .bind(dest.sources)
    .bind(resumed)
    .execute(&mut *c)
    .await?
    .rows_affected();
    if changed == 0 {
        return Ok(());
    }
    sqlx::query("INSERT INTO audit_export_destinations(name) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(dest.name)
        .execute(&mut *c)
        .await?;
    if let Some(start) = off.filter(|t| *t < resumed) {
        // Fan out once to the names registered at resumption. The interval
        // and the refresh commit together, even if a prior batch is pending.
        sqlx::query(
            "INSERT INTO audit_export_events(source,destination,recorded_at,metadata)
            SELECT 'capture',name,$1,$2 FROM audit_export_registrations",
        )
        .bind(resumed)
        .bind(json!({"gap":"capture_off","start":start,"end":resumed}))
        .execute(c)
        .await?;
    }
    Ok(())
}

/// The serial number for an event that only the batch contains.
pub async fn next_serial(c: &mut PgConnection) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT nextval('audit_export_events_serial_seq')")
        .fetch_one(c)
        .await
}

pub const PREPARE_LOCK: &str =
    "SELECT pg_advisory_xact_lock_shared('audit_export_events'::regclass::int,119)";

/// Keep [`sweep`] away until the transaction ends.
pub async fn hold_events(c: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query(PREPARE_LOCK).execute(c).await?;
    Ok(())
}

/// The time of the first event after a cursor.
pub async fn oldest_after(
    c: &mut PgConnection,
    cursor: (i64, i64),
) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(
        "SELECT recorded_at FROM audit_export_events WHERE (writer,serial)>($1,$2)
             ORDER BY writer,serial LIMIT 1",
    )
    .bind(cursor.0)
    .bind(cursor.1)
    .fetch_optional(c)
    .await
}

/// The expired events were reported, so the count begins again.
pub async fn reset_expired(c: &mut PgConnection, name: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE audit_export_registrations SET expired_count=0 WHERE name=$1")
        .bind(name)
        .execute(c)
        .await?;
    Ok(())
}

/// A batch that stays the same until the destination has it.
pub struct Batch<'a> {
    /// The cursor after the events of the batch.
    pub end: (i64, i64),
    /// `None` if none of the events is for this destination.
    pub body: Option<&'a [u8]>,
    pub hash: Option<String>,
    pub oldest: Option<DateTime<Utc>>,
}

pub async fn store_batch(c: &mut PgConnection, name: &str, batch: Batch<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE audit_export_destinations SET writer=$2,serial=$3,pending=$4,
            pending_hash=$5,oldest=$6,rejected=CASE WHEN $4 IS NULL THEN rejected ELSE 0 END
            WHERE name=$1",
    )
    .bind(name)
    .bind(batch.end.0)
    .bind(batch.end.1)
    .bind(batch.body)
    .bind(batch.hash)
    .bind(batch.oldest)
    .execute(c)
    .await?;
    Ok(())
}

/// How a destination answered a batch.
pub struct Answer {
    /// Events that it must have rejected.
    pub rejected: i64,
    /// It reported rejected records.
    pub partial: bool,
    /// Seconds until the next batch after such a report.
    pub pause: f64,
    pub none_accepted: bool,
}

/// Go on to the next batch. Gives the time of the last complete success.
pub async fn finish_batch(
    c: &mut PgConnection,
    name: &str,
    answer: Answer,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(
        "UPDATE audit_export_destinations SET number=number+1,previous=pending_hash,
                pending=NULL,pending_hash=NULL,oldest=NULL,rejected=$2,
                last_success=CASE WHEN $3 THEN last_success ELSE clock_timestamp() END,
                failure=CASE WHEN $3 THEN 'receiver_rejected' END,
                attempts=CASE WHEN $5 THEN least(7,attempts+1) ELSE 0 END,
                retry_at=CASE WHEN $3 THEN clock_timestamp()+make_interval(secs=>$4) END
                WHERE name=$1 RETURNING last_success",
    )
    .bind(name)
    .bind(answer.rejected)
    .bind(answer.partial)
    .bind(answer.pause)
    .bind(answer.none_accepted)
    .fetch_one(c)
    .await
}

/// Keep the batch and send it again after `pause` seconds.
pub async fn retry_batch(
    c: &mut PgConnection,
    name: &str,
    reason: &str,
    pause: f64,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE audit_export_destinations SET failure=$2,
                attempts=least(7,attempts+1),retry_at=clock_timestamp()+make_interval(secs=>$3)
                WHERE name=$1",
    )
    .bind(name)
    .bind(reason)
    .bind(pause)
    .execute(c)
    .await?;
    Ok(())
}

/// Remove events that every destination has read, and expired ones, which
/// then count as lost. Gives the number of removed events.
///
/// Serialize only against page preparation and other sweepers. A sender
/// waiting for a remote acknowledgment holds neither this advisory lock
/// nor the registration row used for loss accounting.
pub async fn sweep(pool: &PgPool) -> sqlx::Result<u64> {
    let mut tx = pool.begin().await?;
    // Queue briefly behind active readers so overlapping page preparations
    // cannot starve expiry. Bound the wait and retry on a later sweep.
    sqlx::query("SET LOCAL lock_timeout='250ms'")
        .execute(&mut *tx)
        .await?;
    if let Err(error) =
        sqlx::query("SELECT pg_advisory_xact_lock('audit_export_events'::regclass::int,119)")
            .execute(&mut *tx)
            .await
    {
        if error.as_database_error().and_then(|e| e.code()).as_deref() == Some("55P03") {
            tx.rollback().await?;
            return Ok(0);
        }
        return Err(error);
    }
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM audit_export_registrations
        WHERE configured_at > now()-interval '30 days')",
    )
    .fetch_one(&mut *tx)
    .await?;
    let passed = sqlx::query(
        "DELETE FROM audit_export_events e USING (
        SELECT writer,serial FROM audit_export_events WHERE (writer,serial) <=
        (SELECT writer,serial FROM audit_export_destinations ORDER BY writer,serial LIMIT 1)
        ORDER BY writer,serial LIMIT 2048 FOR UPDATE SKIP LOCKED
    ) p WHERE (e.writer,e.serial)=(p.writer,p.serial)",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // The indexed timestamp is the local capture time, not the caller's
    // event time. Do not count filtered or already frozen events as lost.
    let expired: i64 = sqlx::query_scalar(
        "WITH removed AS (
        DELETE FROM audit_export_events e USING (
            SELECT writer,serial FROM audit_export_events
            WHERE indexed_at <= CASE WHEN $1 THEN now()-interval '30 days' ELSE 'infinity'::timestamptz END
            ORDER BY indexed_at LIMIT 2048 FOR UPDATE SKIP LOCKED
        ) q WHERE (e.writer,e.serial)=(q.writer,q.serial) RETURNING e.*
    ), losses AS (
        SELECT r.name, count(*) AS n FROM audit_export_registrations r
        JOIN audit_export_destinations d USING(name)
        JOIN removed e ON (e.writer,e.serial)>(d.writer,d.serial)
          AND e.serial>r.first_serial AND (e.destination=r.name OR
              (e.destination IS NULL AND (r.tenants IS NULL OR e.tenant_id=ANY(r.tenants))
               AND (r.sources IS NULL OR e.source=ANY(r.sources))))
        GROUP BY r.name
    ), counted AS (
        UPDATE audit_export_registrations r SET expired_count=expired_count+l.n
        FROM losses l WHERE r.name=l.name
    ) SELECT count(*) FROM removed")
        .bind(active)
        .fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(passed + expired as u64)
}
