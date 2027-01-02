// SPDX-License-Identifier: Apache-2.0
use super::*;

type DbResult<T> = Result<T, sqlx::Error>;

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

pub(super) async fn page(c: &mut PgConnection, cursor: (i64, i64)) -> DbResult<Vec<Event>> {
    sqlx::query_as(PAGE)
        .bind(cursor.0)
        .bind(cursor.1)
        .fetch_all(c)
        .await
}

#[derive(sqlx::FromRow)]
struct Chain {
    definition: String,
    first_serial: i64,
    rejected: i64,
    expired_count: i64,
    writer: i64,
    serial: i64,
    number: i64,
    previous: String,
    pending: Option<Vec<u8>>,
    oldest: Option<DateTime<Utc>>,
    last_success: Option<DateTime<Utc>>,
    failure: Option<String>,
    attempts: i32,
    ready: bool,
}

impl Chain {
    fn observe(&self, slot: &Slot) {
        slot.update(|s| {
            *s = Status {
                oldest: self.oldest,
                last_success: self.last_success,
                pending: self.pending.is_some(),
                failure: self.failure.clone().unwrap_or_default(),
            }
        });
    }
}

async fn lock(c: &mut PgConnection, slot: &Slot, definition: &str) -> DbResult<Option<Chain>> {
    let state: Option<Chain> = sqlx::query_as(
        "SELECT definition,first_serial,rejected,expired_count,writer,serial,number,previous,pending,oldest,last_success,failure,attempts,
         (retry_at IS NULL OR retry_at <= now()) AS ready
         FROM audit_export_destinations d JOIN audit_export_registrations USING(name)
         WHERE name=$1 FOR UPDATE OF d SKIP LOCKED")
        .bind(&slot.dest.name)
        .fetch_optional(c)
        .await?;
    if let Some(row) = &state {
        if row.definition != definition {
            slot.update(|s| s.failure = "configuration".into());
            return Ok(None);
        }
        row.observe(slot);
    }
    Ok(state)
}

// Each replica drains its own filtered counters, even when a different
// replica is sending. Never hold a destination lock to record losses.
async fn flush(pool: &PgPool, slot: &Slot, definition: &str) -> DbResult<()> {
    for (counter, reason) in slot.losses.iter().zip(["capture_dropped", "insert_failed"]) {
        let n = counter.load(Ordering::Relaxed);
        if n == 0 {
            continue;
        }
        let written = sqlx::query(
            "INSERT INTO audit_export_events(source,destination,metadata)
             SELECT 'capture',name,$3 FROM audit_export_registrations
             WHERE name=$1 AND definition=$2",
        )
        .bind(&slot.dest.name)
        .bind(definition)
        .bind(json!({"gap":reason,"count":n}))
        .execute(pool)
        .await?;
        if written.rows_affected() == 1 {
            counter.fetch_sub(n, Ordering::Relaxed);
        }
    }
    Ok(())
}

// Registration is part of preparing the first page. The sequence marker
// only excludes events indexed before this registration. It is never the
// cursor, since transactions can commit out of sequence.
async fn register(c: &mut PgConnection, dest: &Destination, definition: &str) -> DbResult<()> {
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM audit_export_registrations WHERE name=$1
            AND (definition<>$2 OR configured_at>clock_timestamp()-interval '1 minute'))",
    )
    .bind(&dest.name)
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
    .bind(&dest.name)
    .bind(definition)
    .bind(&dest.tenants)
    .bind(&dest.sources)
    .bind(resumed)
    .execute(&mut *c)
    .await?
    .rows_affected();
    if changed == 0 {
        return Ok(());
    }
    sqlx::query("INSERT INTO audit_export_destinations(name) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(&dest.name)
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

// Synthetic counts occupy ordinary batch positions. Their transaction
// commits both the pending document and consumption of the counts.
async fn gaps(c: &mut PgConnection, row: &Chain) -> DbResult<Vec<Value>> {
    let mut records = Vec::new();
    for (reason, count) in [
        ("receiver_rejected", row.rejected),
        ("retention", row.expired_count),
    ] {
        if count > 0 {
            let event: i64 = sqlx::query_scalar("SELECT nextval('audit_export_events_serial_seq')")
                .fetch_one(&mut *c)
                .await?;
            records.push(
                json!({"version":1,"source":"capture","event":event.to_string(),
                "at":Utc::now(),"gap":reason,"count":count}),
            );
        }
    }
    Ok(records)
}

pub(super) const PREPARE_LOCK: &str =
    "SELECT pg_advisory_xact_lock_shared('audit_export_events'::regclass::int,119)";

pub(super) async fn prepare(pool: &PgPool, slot: &Slot, definition: &str) -> DbResult<bool> {
    let dest = &slot.dest;
    flush(pool, slot, definition).await?;
    let mut tx = pool.begin().await?;
    sqlx::query(PREPARE_LOCK).execute(&mut *tx).await?;
    register(&mut tx, dest, definition).await?;
    let Some(row) = lock(&mut tx, slot, definition).await? else {
        // A matching replica can hold the send lock during a refresh.
        tx.commit().await?;
        return Ok(false);
    };
    if row.pending.is_some() || !row.ready {
        tx.commit().await?;
        return Ok(row.ready);
    }
    let events = page(&mut tx, (row.writer, row.serial)).await?;
    let mut selected = gaps(&mut tx, &row).await?;
    let prefix = selected.len();
    if events.is_empty() && selected.is_empty() {
        let oldest: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT recorded_at FROM audit_export_events WHERE (writer,serial)>($1,$2)
             ORDER BY writer,serial LIMIT 1",
        )
        .bind(row.writer)
        .bind(row.serial)
        .fetch_optional(&mut *tx)
        .await?;
        slot.update(|s| s.oldest = oldest);
        tx.commit().await?;
        return Ok(false);
    }
    let mut positions = vec![];
    let mut end = events.len();
    for (index, event) in events.iter().enumerate() {
        if event.serial <= row.first_serial {
            continue;
        }
        let matches = match &event.destination {
            Some(name) => name == &dest.name,
            None => event
                .tenant_id
                .as_ref()
                .is_some_and(|t| dest.accepts(t, &event.source)),
        };
        if matches {
            if selected.len() == 128 {
                end = index;
                break;
            }
            selected.push(event.record());
            positions.push(index);
        }
    }
    // If filters consumed an entire page, keep the gap counts while we
    // advance to the next page. A short or empty page can end the stream.
    let skip = positions.is_empty() && events.len() == 128;
    let (body, hash, oldest) = if selected.is_empty() || skip {
        (None, None, None)
    } else {
        let oldest = positions
            .first()
            .map_or_else(Utc::now, |i| events[*i].recorded_at);
        loop {
            let (body, hash) = encode(dest.form, row.number + 1, &row.previous, &selected);
            if body.len() <= MAX_BYTES {
                break (Some(body), Some(hash), Some(oldest));
            }
            // Always keep the prefix and at least one ordinary event if
            // available. Resume at the first event that did not fit.
            let split = (selected.len() - prefix) / 2;
            if split == 0 {
                return Err(sqlx::Error::Protocol("audit event exceeds limit".into()));
            }
            end = positions[split];
            selected.truncate(prefix + split);
        }
    };
    let last = events[..end]
        .last()
        .map_or((row.writer, row.serial), |e| (e.writer, e.serial));
    if prefix > 0 && body.is_some() {
        sqlx::query("UPDATE audit_export_registrations SET expired_count=0 WHERE name=$1")
            .bind(&dest.name)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "UPDATE audit_export_destinations SET writer=$2,serial=$3,pending=$4,
            pending_hash=$5,oldest=$6,rejected=CASE WHEN $4 IS NULL THEN rejected ELSE 0 END
            WHERE name=$1",
    )
    .bind(&dest.name)
    .bind(last.0)
    .bind(last.1)
    .bind(&body)
    .bind(hash)
    .bind(oldest)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    slot.update(|s| {
        s.pending = body.is_some();
        s.oldest = oldest;
    });
    Ok(true)
}

// Serialize only against page preparation and other sweepers. A sender
// waiting for a remote acknowledgment holds neither this advisory lock
// nor the registration row used for loss accounting.
pub(super) async fn sweep(pool: &PgPool) -> DbResult<u64> {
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

pub(crate) fn spawn_cleanup(workers: &crate::lifecycle::Workers, pool: &PgPool) {
    let pool = pool.clone();
    workers.start(async move {
        loop {
            let pause = match sweep(&pool).await {
                Ok(2048..) => Duration::from_millis(100),
                Ok(_) => Duration::from_secs(60),
                Err(_) => {
                    tracing::warn!("audit export cleanup failed");
                    Duration::from_secs(60)
                }
            };
            tokio::time::sleep(pause).await;
        }
    });
}

fn backoff(attempts: i32) -> i32 {
    (1i32 << attempts.clamp(0, 6)).min(60)
}

// OTLP reports a count, not identities. Count only ordinary events that
// must have been rejected even if every gap was rejected. A gap alone
// therefore cannot generate another gap. Use the frozen document so a
// replica taking over applies the same bound as the original sender.
fn rejection_summary(bytes: &[u8], reported: i64) -> DbResult<(i64, bool)> {
    let invalid = || sqlx::Error::Protocol("invalid pending OTLP batch".into());
    let doc: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let logs = doc["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
        .as_array()
        .ok_or_else(invalid)?;
    let mut gaps = 0;
    for entry in logs {
        let raw = entry["body"]["stringValue"].as_str().ok_or_else(invalid)?;
        let record: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
        if record.get("gap").is_some() {
            gaps += 1;
        }
    }
    let sent = logs.len() as i64;
    // Backoff depends on all records sent, including gaps. Only the loss
    // count uses the conservative bound for ordinary events.
    Ok(((reported.min(sent) - gaps).max(0), reported >= sent))
}

fn retry_pause(attempts: i32, requested: Option<u64>) -> f64 {
    let jitter = f64::from(uuid::Uuid::new_v4().as_bytes()[0]) / 256.0;
    (f64::from(backoff(attempts)) + jitter)
        .max(requested.unwrap_or_default() as f64)
        .min(60.0)
}

// Reacquire after the durable prepare. The lock covers one network
// attempt on a private pool. Neither capture nor retention takes it.
pub(super) async fn tick(
    pool: &PgPool,
    slot: &Slot,
    definition: &str,
    client: &reqwest::Client,
) -> DbResult<bool> {
    if !prepare(pool, slot, definition).await? {
        return Ok(false);
    }
    let mut tx = pool.begin().await?;
    let Some(row) = lock(&mut tx, slot, definition).await? else {
        return Ok(false);
    };
    let Some(bytes) = row.pending else {
        return Ok(true);
    };
    if !row.ready {
        return Ok(false);
    }
    let mut wait = None;
    let result = tokio::time::timeout(
        Duration::from_secs(6),
        deliver(client, &slot.dest, &bytes, &mut wait),
    )
    .await
    .unwrap_or(Err("timeout"));
    match result {
        Ok(reported) => {
            let partial = reported > 0;
            let (rejected, none_accepted) = if partial {
                rejection_summary(&bytes, reported)?
            } else {
                (0, false)
            };
            let pause = retry_pause(if none_accepted { row.attempts } else { 0 }, None);
            let last: Option<DateTime<Utc>> = sqlx::query_scalar(
                "UPDATE audit_export_destinations SET number=number+1,previous=pending_hash,
                pending=NULL,pending_hash=NULL,oldest=NULL,rejected=$2,
                last_success=CASE WHEN $3 THEN last_success ELSE clock_timestamp() END,
                failure=CASE WHEN $3 THEN 'receiver_rejected' END,
                attempts=CASE WHEN $5 THEN least(7,attempts+1) ELSE 0 END,
                retry_at=CASE WHEN $3 THEN clock_timestamp()+make_interval(secs=>$4) END
                WHERE name=$1 RETURNING last_success",
            )
            .bind(&slot.dest.name)
            .bind(rejected)
            .bind(partial)
            .bind(pause)
            .bind(none_accepted)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            slot.update(|s| {
                *s = Status {
                    last_success: last,
                    failure: if partial {
                        "receiver_rejected".into()
                    } else {
                        String::new()
                    },
                    ..Status::default()
                }
            });
            Ok(!partial)
        }
        Err(reason) => {
            let pause = retry_pause(row.attempts, wait);
            // Keep a known rejection visible through later transport failures.
            let reason = if row.failure.as_deref() == Some("receiver_rejected") {
                "receiver_rejected"
            } else {
                reason
            };
            sqlx::query(
                "UPDATE audit_export_destinations SET failure=$2,
                attempts=least(7,attempts+1),retry_at=clock_timestamp()+make_interval(secs=>$3)
                WHERE name=$1",
            )
            .bind(&slot.dest.name)
            .bind(reason)
            .bind(pause)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            slot.update(|s| s.failure = reason.into());
            Ok(false)
        }
    }
}

#[test]
fn backoff_is_bounded() {
    assert_eq!(
        (0..9).map(backoff).collect::<Vec<_>>(),
        [1, 2, 4, 8, 16, 32, 60, 60, 60]
    );
}
