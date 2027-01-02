// SPDX-License-Identifier: Apache-2.0
//! Durable delivery of Matrix journal metadata. The journal writer never
//! waits on a delivery lock, and a pending document survives journal expiry.
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, sqlx::Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Form {
    Https,
    Otlp,
    Syslog,
}

pub struct Stream {
    pub form: Form,
    pub name: String,
    pub definition: String,
    pub tenants: Option<Vec<String>>,
}

#[derive(Default, Debug, Clone)]
pub struct Status {
    pub oldest: Option<DateTime<Utc>>,
    pub last_success: Option<DateTime<Utc>>,
    pub pending: bool,
    pub failure: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Head {
    definition: String,
    first_serial: i64,
    writer: i64,
    serial: i64,
    number: i64,
    previous: String,
    pending: Option<Vec<u8>>,
    expired_count: i64,
    rejected: i64,
    oldest: Option<DateTime<Utc>>,
    last_success: Option<DateTime<Utc>>,
    failure: Option<String>,
    attempts: i32,
    ready: bool,
}

#[derive(sqlx::FromRow)]
struct Event {
    writer: i64,
    serial: i64,
    tenant_id: Option<String>,
    destination: Option<String>,
    recorded_at: DateTime<Utc>,
    metadata: Option<Value>,
}

impl Event {
    fn record(&self) -> Value {
        let source = if self.destination.is_some() {
            "capture"
        } else {
            "journal"
        };
        let mut record = json!({"version":1,"source":source,"event":self.serial.to_string(),"at":self.recorded_at});
        if let Some(t) = &self.tenant_id {
            if t.len() > 256 {
                record["gap"] = json!("tenant_too_long");
                return record;
            }
            record["tenant"] = json!(t);
        }
        if let Some(metadata) = &self.metadata {
            // The insert trigger restricts the text values. Keep a closed
            // field list here too, even when reading an older index row.
            for field in [
                "kind",
                "outcome",
                "via",
                "class",
                "redacted",
                "rows_out",
                "bytes_out",
                "duration_ms",
                "source_ms",
                "seal_ms",
                "gap",
                "start",
                "end",
            ] {
                if let Some(value) = metadata.get(field) {
                    record[field] = value.clone();
                }
            }
        } else {
            record["gap"] = json!("retention");
        }
        record
    }
}

fn encode(form: Form, number: i64, previous: &str, records: &[Value]) -> (Vec<u8>, String) {
    let build = |hash: &str| {
        let doc = match form {
            Form::Https | Form::Syslog => {
                json!({"version":1,"number":number,"previous":previous,"hash":hash,"records":records})
            }
            Form::Otlp => {
                let logs: Vec<_> = records
                    .iter()
                    .map(|r| json!({"body":{"stringValue":r.to_string()}}))
                    .collect();
                json!({"resourceLogs":[{"scopeLogs":[{
                    "scope":{"name":"munarium.audit","version":"1","attributes":[
                        {"key":"audit.number","value":{"intValue":number.to_string()}},
                        {"key":"audit.previous","value":{"stringValue":previous}},
                        {"key":"audit.hash","value":{"stringValue":hash}}
                    ]},"logRecords":logs
                }]}]})
            }
        };
        doc.to_string().into_bytes()
    };
    let hash = hex::encode(Sha256::digest(build(&"0".repeat(64))));
    (build(&hash), hash)
}

impl Stream {
    async fn register(&self, c: &mut PgConnection) -> Result<()> {
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM matrix.audit_export_registrations WHERE name=$1
             AND (definition<>$2 OR configured_at>clock_timestamp()-interval '1 minute'))",
        )
        .bind(&self.name)
        .bind(&self.definition)
        .fetch_one(&mut *c)
        .await?;
        if current {
            return Ok(());
        }
        // Only a refresh needs the global horizon. Concurrent replicas
        // must agree whether this is the first refresh after a capture gap.
        sqlx::query(
            "SELECT pg_advisory_xact_lock('matrix.audit_export_registrations'::regclass::int,23)",
        )
        .execute(&mut *c)
        .await?;
        let (off, now):(Option<DateTime<Utc>>,DateTime<Utc>)=sqlx::query_as(
            "SELECT max(configured_at)+interval '30 days',clock_timestamp() FROM matrix.audit_export_registrations"
        ).fetch_one(&mut *c).await?;
        let changed=sqlx::query(
            "INSERT INTO matrix.audit_export_registrations AS r (name,definition,tenants,configured_at)
             VALUES ($1,$2,$3,$4) ON CONFLICT(name) DO UPDATE SET configured_at=$4
             WHERE r.definition=$2 AND r.configured_at<=$4-interval '1 minute'"
        ).bind(&self.name).bind(&self.definition).bind(&self.tenants).bind(now)
            .execute(&mut *c).await?.rows_affected();
        if changed == 0 {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO matrix.audit_export_destinations(name) VALUES ($1) ON CONFLICT DO NOTHING",
        )
        .bind(&self.name)
        .execute(&mut *c)
        .await?;
        if let Some(start) = off.filter(|at| *at < now) {
            sqlx::query(
                "INSERT INTO matrix.audit_export_events(destination,recorded_at,metadata)
                SELECT name,$1,$2 FROM matrix.audit_export_registrations",
            )
            .bind(now)
            .bind(json!({"gap":"capture_off","start":start,"end":now}))
            .execute(c)
            .await?;
        }
        Ok(())
    }

    async fn lock(&self, c: &mut PgConnection) -> Result<Option<Head>> {
        sqlx::query_as(
            "SELECT definition,first_serial,writer,serial,number,previous,pending,expired_count,rejected,
             oldest,last_success,failure,attempts,(retry_at IS NULL OR retry_at<=now()) AS ready
             FROM matrix.audit_export_destinations d JOIN matrix.audit_export_registrations USING(name)
             WHERE name=$1 FOR UPDATE OF d SKIP LOCKED"
        ).bind(&self.name).fetch_optional(c).await
    }

    /// Return the visible status and whether to poll again immediately.
    /// The commit is the delivery boundary, independent of the receiver.
    pub async fn prepare(&self, pool: &PgPool) -> Result<Option<(Status, bool)>> {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock_shared('matrix.audit_export_events'::regclass::int,23)",
        )
        .execute(&mut *tx)
        .await?;
        self.register(&mut tx).await?;
        let Some(row) = self.lock(&mut tx).await? else {
            tx.commit().await?;
            return Ok(None);
        };
        if row.definition != self.definition {
            tx.commit().await?;
            return Ok(Some((
                Status {
                    failure: Some("configuration".into()),
                    ..Default::default()
                },
                false,
            )));
        }
        let mut state = Status {
            oldest: row.oldest,
            last_success: row.last_success,
            pending: row.pending.is_some(),
            failure: row.failure,
        };
        if state.pending || !row.ready {
            tx.commit().await?;
            return Ok(Some((state, row.ready)));
        }
        // An earlier transaction may still commit a lower position.
        let events:Vec<Event>=sqlx::query_as(
            "SELECT writer,serial,tenant_id,destination,recorded_at,metadata FROM matrix.audit_export_events
            WHERE (writer,serial)>($1,$2) AND writer<pg_snapshot_xmin(pg_current_snapshot())::text::bigint
            ORDER BY writer,serial LIMIT 128"
        ).bind(row.writer).bind(row.serial).fetch_all(&mut *tx).await?;
        let mut records = Vec::new();
        for (reason, count) in [
            ("receiver_rejected", row.rejected),
            ("retention", row.expired_count),
        ] {
            if count == 0 {
                continue;
            }
            let serial: i64 =
                sqlx::query_scalar("SELECT nextval('matrix.audit_export_events_serial_seq')")
                    .fetch_one(&mut *tx)
                    .await?;
            records.push(
                json!({"version":1,"source":"capture","event":serial.to_string(),
                "at":Utc::now(),"gap":reason,"count":count}),
            );
        }
        if events.is_empty() && records.is_empty() {
            state.oldest = sqlx::query_scalar(
                "SELECT recorded_at FROM matrix.audit_export_events WHERE (writer,serial)>($1,$2)
                 ORDER BY writer,serial LIMIT 1",
            )
            .bind(row.writer)
            .bind(row.serial)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Some((state, false)));
        }
        let prefix = records.len();
        let mut positions = Vec::new();
        let mut end = events.len();
        for (i, event) in events.iter().enumerate() {
            if event.serial <= row.first_serial {
                continue;
            }
            let matched = match &event.destination {
                Some(name) => *name == self.name,
                None => event
                    .tenant_id
                    .as_ref()
                    .is_some_and(|t| self.tenants.as_ref().is_none_or(|ts| ts.contains(t))),
            };
            if matched {
                if records.len() == 128 {
                    end = i;
                    break;
                }
                positions.push(i);
                records.push(event.record());
            }
        }
        let skip = positions.is_empty() && events.len() == 128;
        let (pending, hash) = if records.is_empty() || skip {
            (None, None)
        } else {
            state.oldest = Some(
                positions
                    .first()
                    .map_or_else(Utc::now, |i| events[*i].recorded_at),
            );
            loop {
                let (bytes, hash) = encode(self.form, row.number + 1, &row.previous, &records);
                if bytes.len() <= 262144 {
                    break (Some(bytes), Some(hash));
                }
                let split = (records.len() - prefix) / 2;
                if split == 0 {
                    return Err(sqlx::Error::Protocol(
                        "journal record exceeds batch bound".into(),
                    ));
                }
                end = positions[split];
                records.truncate(prefix + split);
            }
        };
        let last = events[..end]
            .last()
            .map_or((row.writer, row.serial), |e| (e.writer, e.serial));
        if row.expired_count > 0 && pending.is_some() {
            sqlx::query(
                "UPDATE matrix.audit_export_registrations SET expired_count=0 WHERE name=$1",
            )
            .bind(&self.name)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE matrix.audit_export_destinations SET writer=$2,serial=$3,pending=$4,
            pending_hash=$5,oldest=$6,rejected=CASE WHEN $4 IS NULL THEN rejected ELSE 0 END WHERE name=$1",
        )
        .bind(&self.name)
        .bind(last.0)
        .bind(last.1)
        .bind(&pending)
        .bind(hash)
        .bind(state.oldest)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        state.pending = pending.is_some();
        Ok(Some((state, true)))
    }

    /// A committed pending batch has exactly one sender. Dropping this
    /// transaction leaves the same bytes available to another replica.
    pub async fn claim(&self, pool: &PgPool) -> Result<Option<Attempt>> {
        let mut tx = pool.begin().await?;
        let Some(row) = self.lock(&mut tx).await? else {
            return Ok(None);
        };
        if row.definition != self.definition || !row.ready {
            return Ok(None);
        }
        Ok(row.pending.map(|bytes| Attempt {
            tx,
            bytes,
            name: self.name.clone(),
            attempts: row.attempts,
        }))
    }
}

pub struct Attempt {
    tx: Transaction<'static, Postgres>,
    name: String,
    attempts: i32,
    pub bytes: Vec<u8>,
}

// OTLP reports a count, not identities. Count only ordinary events that
// must have been rejected even if every gap was rejected. A gap alone
// therefore cannot generate another gap. Use the frozen document so a
// replica taking over applies the same bound as the original sender.
fn rejection_summary(bytes: &[u8], reported: i64) -> Result<(i64, bool)> {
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

impl Attempt {
    /// OTLP partial success advances the chain even if the reported
    /// count covers the entire batch. Never resend accepted records.
    pub async fn partial(mut self, reported: i64) -> Result<()> {
        let (rejected, all) = rejection_summary(&self.bytes, reported)?;
        let pause = if all {
            1i32 << self.attempts.clamp(0, 6)
        } else {
            1
        };
        sqlx::query(
            "UPDATE matrix.audit_export_destinations SET number=number+1,previous=pending_hash,
            pending=NULL,pending_hash=NULL,oldest=NULL,rejected=$2,failure='receiver_rejected',
            attempts=CASE WHEN $3 THEN least(7,attempts+1) ELSE 0 END,
            retry_at=clock_timestamp()+make_interval(secs=>least(60,$4+random())) WHERE name=$1",
        )
        .bind(self.name)
        .bind(rejected)
        .bind(all)
        .bind(f64::from(pause))
        .execute(&mut *self.tx)
        .await?;
        self.tx.commit().await
    }

    pub async fn complete(mut self) -> Result<DateTime<Utc>> {
        let at = sqlx::query_scalar(
            "UPDATE matrix.audit_export_destinations SET number=number+1,previous=pending_hash,
             pending=NULL,pending_hash=NULL,oldest=NULL,last_success=clock_timestamp(),
             failure=NULL,attempts=0,retry_at=NULL WHERE name=$1 RETURNING last_success",
        )
        .bind(self.name)
        .fetch_one(&mut *self.tx)
        .await?;
        self.tx.commit().await?;
        Ok(at)
    }
    pub async fn retry(mut self, reason: &'static str, retry_after: Option<u64>) -> Result<()> {
        let base = (1u64 << self.attempts.clamp(0, 6))
            .max(retry_after.unwrap_or(0))
            .min(60);
        sqlx::query("UPDATE matrix.audit_export_destinations SET failure=$2,
            attempts=least(7,attempts+1),retry_at=clock_timestamp()+make_interval(secs=>least(60,$3+random()))
            WHERE name=$1")
            .bind(self.name).bind(reason).bind(base as f64).execute(&mut *self.tx).await?;
        self.tx.commit().await
    }
}

/// Remove passed positions first. Count old unread positions for every
/// matching destination, including streams with a locked pending batch.
pub async fn sweep(pool: &PgPool) -> Result<u64> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='250ms'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock('matrix.audit_export_events'::regclass::int,23)")
        .execute(&mut *tx)
        .await?;
    let passed=sqlx::query(
        "DELETE FROM matrix.audit_export_events e USING (
            SELECT writer,serial FROM matrix.audit_export_events WHERE (writer,serial)<=
                (SELECT writer,serial FROM matrix.audit_export_destinations ORDER BY writer,serial LIMIT 1)
            ORDER BY writer,serial LIMIT 2048 FOR UPDATE SKIP LOCKED
         ) p WHERE (e.writer,e.serial)=(p.writer,p.serial)"
    ).execute(&mut *tx).await?.rows_affected();
    let expired: i64 = sqlx::query_scalar(
        "WITH removed AS (
           DELETE FROM matrix.audit_export_events e USING (
             SELECT writer,serial FROM matrix.audit_export_events WHERE indexed_at<=
               CASE WHEN EXISTS(SELECT FROM matrix.audit_export_registrations
                                    WHERE configured_at>now()-interval '30 days')
                 THEN now()-interval '30 days' ELSE 'infinity'::timestamptz END
             ORDER BY indexed_at LIMIT 2048 FOR UPDATE SKIP LOCKED
           ) q WHERE (e.writer,e.serial)=(q.writer,q.serial) RETURNING e.*
         ), losses AS (
           SELECT r.name,count(*) AS n FROM matrix.audit_export_registrations r
           JOIN matrix.audit_export_destinations d USING(name)
           JOIN removed e ON (e.writer,e.serial)>(d.writer,d.serial)
             AND e.serial>r.first_serial AND (e.destination=r.name OR
               (e.destination IS NULL AND (r.tenants IS NULL OR e.tenant_id=ANY(r.tenants))))
           GROUP BY r.name
         ), counted AS (
           UPDATE matrix.audit_export_registrations r SET expired_count=expired_count+l.n
           FROM losses l WHERE r.name=l.name
         ) SELECT count(*) FROM removed",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(passed + expired as u64)
}
