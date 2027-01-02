// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_store_pg::audit_export as db;
pub(super) use munarium_store_pg::audit_export::{page, sweep, Chain, Event};

type DbResult<T> = Result<T, sqlx::Error>;

fn observe(row: &Chain, slot: &Slot) {
    slot.update(|s| {
        *s = Status {
            oldest: row.oldest,
            last_success: row.last_success,
            pending: row.pending.is_some(),
            failure: row.failure.clone().unwrap_or_default(),
        }
    });
}

async fn lock(c: &mut PgConnection, slot: &Slot, definition: &str) -> DbResult<Option<Chain>> {
    let state = db::lock(c, &slot.dest.name).await?;
    if let Some(row) = &state {
        if row.definition != definition {
            slot.update(|s| s.failure = "configuration".into());
            return Ok(None);
        }
        observe(row, slot);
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
        let loss = json!({"gap":reason,"count":n});
        if db::add_loss(pool, &slot.dest.name, definition, loss).await? {
            counter.fetch_sub(n, Ordering::Relaxed);
        }
    }
    Ok(())
}

fn registration(dest: &Destination) -> db::Registration<'_> {
    db::Registration {
        name: &dest.name,
        tenants: dest.tenants.as_deref(),
        sources: dest.sources.as_deref(),
    }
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
            let event = db::next_serial(c).await?;
            records.push(
                json!({"version":1,"source":"capture","event":event.to_string(),
                "at":Utc::now(),"gap":reason,"count":count}),
            );
        }
    }
    Ok(records)
}

pub(super) async fn prepare(pool: &PgPool, slot: &Slot, definition: &str) -> DbResult<bool> {
    let dest = &slot.dest;
    flush(pool, slot, definition).await?;
    let mut tx = pool.begin().await?;
    db::hold_events(&mut tx).await?;
    db::register(&mut tx, registration(dest), definition).await?;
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
        let oldest = db::oldest_after(&mut tx, (row.writer, row.serial)).await?;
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
        db::reset_expired(&mut tx, &dest.name).await?;
    }
    let batch = db::Batch {
        end: last,
        body: body.as_deref(),
        hash,
        oldest,
    };
    db::store_batch(&mut tx, &dest.name, batch).await?;
    tx.commit().await?;
    slot.update(|s| {
        s.pending = body.is_some();
        s.oldest = oldest;
    });
    Ok(true)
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
            let answer = db::Answer {
                rejected,
                partial,
                pause,
                none_accepted,
            };
            let last = db::finish_batch(&mut tx, &slot.dest.name, answer).await?;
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
            db::retry_batch(&mut tx, &slot.dest.name, reason, pause).await?;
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
