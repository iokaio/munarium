// SPDX-License-Identifier: Apache-2.0
//! Optional physical standby reads. The decision on the primary names the
//! data and a lower replay bound. No decision or release check uses this pool.

use sqlx::{
    pool::PoolConnection,
    postgres::{PgArguments, PgPoolOptions, PgRow},
    query::Query,
    Connection, PgPool, Postgres, Row,
};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const ATTEMPT: Duration = Duration::from_millis(250);
const PAUSE: Duration = Duration::from_secs(1);

/// Uncorrelated subquery, evaluated under the decision snapshot. The
/// insert position covers every commit already visible to this statement.
pub const ADMISSION: &str = "(SELECT jsonb_build_array(h.marker,pg_current_wal_insert_lsn()::text)
    FROM replica_history h JOIN server_installation i USING (singleton,installation_id,recovery_epoch)
    WHERE h.database_name=current_database()
      AND h.database_oid=(SELECT oid::bigint FROM pg_database WHERE datname=current_database())
      AND h.timeline=left(pg_walfile_name(pg_current_wal_insert_lsn()),8)
      AND NOT pg_is_in_recovery()) AS replica_position";

#[derive(Clone)]
pub struct LogPosition {
    marker: Uuid,
    lsn: String,
}

type Identity = (i64, String, i64, String);

/// Only errors of an optional capability justify a second admission.
/// A lost connection, timeout or overload must keep its original error.
pub fn proof_unavailable(error: &sqlx::Error) -> bool {
    error.as_database_error().is_some_and(|db| {
        matches!(
            db.code().as_deref(),
            Some("42501" | "42883" | "42P01" | "55000")
        )
    })
}

fn data_error(error: sqlx::Error) -> Event {
    if error
        .as_database_error()
        .is_some_and(|db| db.code().as_deref() == Some("57014"))
    {
        Event::Timeout
    } else if matches!(error, sqlx::Error::Io(_) | sqlx::Error::Protocol(_)) {
        Event::Connection
    } else {
        Event::Unavailable
    }
}

#[derive(Default)]
struct Health {
    retry: Option<Instant>,
    last_read: Option<Instant>,
}

#[derive(Clone, Copy)]
enum Event {
    Read,
    Lag,
    History,
    Unavailable,
    Connection,
    Timeout,
    Paused,
    Probe,
    Disabled,
}

const EVENTS: [&str; 9] = [
    "read",
    "lag",
    "history",
    "unavailable",
    "connection",
    "timeout",
    "paused",
    "probe",
    "disabled",
];

pub struct ReplicaReads {
    backend: Option<(PgPool, String)>,
    identity: OnceLock<Identity>,
    marker: OnceLock<Uuid>,
    disabled: AtomicBool,
    health: Mutex<Health>,
    counts: [AtomicU64; EVENTS.len()],
}

impl ReplicaReads {
    fn settings(
        url: &str,
        function: &str,
        connections: u32,
    ) -> Option<(sqlx::postgres::PgConnectOptions, String)> {
        if connections == 0 || url.trim().is_empty() {
            return None;
        }
        let proof = proof_sql(function)?;
        let options = url.parse().ok()?;
        Some((options, proof))
    }

    /// Whether these settings would create a lazy pool. No connection is opened.
    pub fn valid_settings(url: &str, function: &str, connections: u32) -> bool {
        Self::settings(url, function, connections).is_some()
    }

    /// The URL is secret. Neither the URL nor a driver error is reported.
    pub fn new(url: &str, function: &str, connections: u32) -> Arc<Self> {
        let backend = Self::settings(url, function, connections).map(|(options, proof)| {
            // A transaction pooler can reject startup parameters and hand
            // out a different backend for the next transaction. Set limits
            // locally after BEGIN, never on the borrowed session.
            let pool = PgPoolOptions::new()
                .max_connections(connections)
                .test_before_acquire(false)
                .acquire_timeout(ATTEMPT)
                .connect_lazy_with(options.extra_float_digits(None));
            (pool, proof)
        });
        let reads = Arc::new(Self {
            backend,
            identity: OnceLock::new(),
            marker: OnceLock::new(),
            disabled: AtomicBool::new(false),
            health: Mutex::default(),
            counts: Default::default(),
        });
        if reads.backend.is_none() {
            reads.disable();
        }
        reads
    }

    fn count(&self, event: Event) {
        self.counts[event as usize].fetch_add(1, Ordering::Relaxed);
    }

    pub fn counters(&self) -> impl Iterator<Item = (&'static str, u64)> + '_ {
        EVENTS
            .into_iter()
            .zip(self.counts.iter().map(|v| v.load(Ordering::Relaxed)))
    }

    pub fn enabled(&self) -> bool {
        !self.disabled.load(Ordering::Acquire)
    }

    /// Any change of writer identity requires a new registration. Never
    /// adopt a different primary during a request or keep old reader sessions.
    pub fn disable(&self) {
        if !self.disabled.swap(true, Ordering::AcqRel) {
            self.count(Event::Disabled);
            if let Some((pool, _)) = &self.backend {
                let pool = pool.clone();
                tokio::spawn(async move { pool.close().await });
            }
        }
    }

    pub fn primary_options(self: &Arc<Self>) -> PgPoolOptions {
        let reads = Arc::clone(self);
        crate::session::pool_options().after_connect(move |conn, _| {
            let reads = Arc::clone(&reads);
            Box::pin(async move {
                crate::session::limit_connection(conn).await?;
                if sqlx::query_scalar::<_, bool>("SELECT pg_is_in_recovery()")
                    .fetch_one(&mut *conn)
                    .await?
                {
                    reads.disable();
                    return Err(sqlx::Error::Protocol(
                        "primary connection is in recovery".into(),
                    ));
                }
                if reads.enabled() {
                    let id = sqlx::query_as::<_, Identity>(
                        "SELECT (pg_control_system()).system_identifier, current_database()::text,
                          oid::bigint, left(pg_walfile_name(pg_current_wal_insert_lsn()),8)
                          FROM pg_database WHERE datname=current_database()",
                    )
                    .fetch_one(&mut *conn)
                    .await;
                    match id {
                        Ok(id) if reads.identity.get_or_init(|| id.clone()) == &id => {}
                        Ok(_) => reads.disable(),
                        Err(error) if proof_unavailable(&error) => reads.disable(),
                        Err(error) => return Err(error),
                    }
                }
                Ok(())
            })
        })
    }

    /// A singleton shared by all processes on this writer. The random value
    /// changes only on a new history, including recovery epoch changes.
    pub async fn register(&self, primary: &PgPool) {
        let Some((system, name, oid, timeline)) = self.identity.get().filter(|_| self.enabled())
        else {
            self.disable();
            return;
        };
        let register = sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO replica_history AS h
               (system_id,database_name,database_oid,timeline,installation_id,recovery_epoch,marker)
             SELECT $1,$2,$3,$4,installation_id,recovery_epoch,gen_random_uuid()
             FROM server_installation WHERE singleton
             ON CONFLICT (singleton) DO UPDATE SET
               marker=CASE WHEN (h.system_id,h.database_name,h.database_oid,h.timeline,
                           h.installation_id,h.recovery_epoch) =
                           ($1,$2,$3,$4,excluded.installation_id,excluded.recovery_epoch)
                           THEN h.marker ELSE excluded.marker END,
               system_id=$1,database_name=$2,database_oid=$3,timeline=$4,
               installation_id=excluded.installation_id,recovery_epoch=excluded.recovery_epoch
             RETURNING marker",
        )
        .bind(system)
        .bind(name)
        .bind(oid)
        .bind(timeline)
        .fetch_one(primary);
        match tokio::time::timeout(Duration::from_secs(2), register).await {
            Ok(Ok(marker)) => {
                let _ = self.marker.set(marker);
            }
            _ => self.disable(),
        }
    }

    pub fn position(&self, row: &PgRow) -> Option<LogPosition> {
        let value = row.try_get::<sqlx::types::Json<(Uuid, String)>, _>("replica_position");
        match value {
            Ok(sqlx::types::Json((marker, lsn)))
                if Some(&marker) == self.marker.get() && self.enabled() =>
            {
                Some(LogPosition { marker, lsn })
            }
            _ => {
                self.disable();
                None
            }
        }
    }

    /// Only for a single data statement whose immutable identifiers and
    /// bounds came from the same decision as this position. A failed attempt
    /// never returns partial rows. Dropping this future cancels the request.
    pub async fn fetch<'q>(
        &self,
        position: &LogPosition,
        query: Query<'q, Postgres, PgArguments>,
    ) -> Option<Vec<PgRow>> {
        if !self.enabled() || self.marker.get() != Some(&position.marker) {
            return None;
        }
        let probe = {
            let mut health = self
                .health
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match health.retry {
                Some(after) if Instant::now() < after => {
                    self.count(Event::Paused);
                    return None;
                }
                Some(_) => {
                    // Reserve the probe. Cancellation leaves a bounded pause.
                    health.retry = Some(Instant::now() + PAUSE);
                    self.count(Event::Probe);
                    true
                }
                None => false,
            }
        };
        let mut connected = false;
        let result = tokio::time::timeout(ATTEMPT, self.attempt(position, query, &mut connected))
            .await
            .unwrap_or(Err(if connected {
                Event::Timeout
            } else {
                Event::Connection
            }));
        let mut health = self
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match result {
            Ok(rows) if self.enabled() => {
                self.count(Event::Read);
                health.last_read = Some(Instant::now());
                if probe {
                    health.retry = None;
                }
                Some(rows)
            }
            Ok(_) => None,
            Err(reason) => {
                self.count(reason);
                // An isolated lag or slow statement is not a fleet outage.
                if probe
                    || matches!(reason, Event::History | Event::Connection)
                    || health.last_read.is_none_or(|last| last.elapsed() >= PAUSE)
                {
                    health.retry = Some(Instant::now() + PAUSE);
                }
                None
            }
        }
    }

    async fn attempt(
        &self,
        position: &LogPosition,
        query: Query<'_, Postgres, PgArguments>,
        connected: &mut bool,
    ) -> Result<Vec<PgRow>, Event> {
        let (pool, proof) = self.backend.as_ref().ok_or(Event::Unavailable)?;
        // A restart can leave several dead idle sockets. Discard those
        // before sending the statement, within the same attempt budget.
        let mut idle = pool.num_idle();
        loop {
            let mut lease = Lease {
                conn: pool.acquire().await.map_err(|_| Event::Connection)?,
                clean: false,
            };
            // One simple-protocol exchange. Respect shorter role limits and
            // pin the backend even through a transaction pooler. The statement
            // after the proof must take its own snapshot.
            let mut tx = match lease
                .conn
                .begin_with(
                    "BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY;
             SELECT set_config(name,least(nullif(setting::int,0),cap)::text,true)
               FROM pg_settings JOIN (VALUES ('statement_timeout',200),
                    ('idle_in_transaction_session_timeout',60000)) limits(name,cap) USING(name)",
                )
                .await
            {
                Ok(tx) => tx,
                Err(_) if idle > 0 => {
                    idle -= 1;
                    continue;
                }
                Err(_) => return Err(Event::Connection),
            };
            *connected = true;
            let check = || {
                sqlx::query_as::<_, (bool, bool)>(proof)
                    .bind(position.marker)
                    .bind(&position.lsn)
            };
            for pass in 0..2 {
                match check()
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|_| Event::Unavailable)?
                {
                    (true, true) => break,
                    (true, false) if pass == 0 => {
                        tokio::time::sleep(Duration::from_millis(2)).await
                    }
                    (true, false) => return Err(Event::Lag),
                    (false, _) => return Err(Event::History),
                }
            }
            let rows = query.fetch_all(&mut *tx).await.map_err(data_error)?;
            // Promotion during the query must also discard an empty result.
            if !sqlx::query_scalar::<_, bool>("SELECT pg_is_in_recovery()")
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| Event::Unavailable)?
            {
                return Err(Event::History);
            }
            tx.commit().await.map_err(|_| Event::Unavailable)?;
            lease.clean = true;
            return Ok(rows);
        }
    }
}

// Never return a timed-out, cancelled or unverified backend to the pool.
struct Lease {
    conn: PoolConnection<Postgres>,
    clean: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if !self.clean {
            self.conn.close_on_drop();
        }
    }
}

fn proof_sql(function: &str) -> Option<String> {
    let (schema, name) = function.split_once('.')?;
    for part in [schema, name] {
        if part.is_empty()
            || part.len() > 63
            || !part
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return None;
        }
    }
    // Require exactly one visible receiver. Even a logical copy of the
    // marker must prove its physical system, database and timeline here.
    Some(format!(
        r#"SELECT count(*)=1 AND coalesce(bool_and(
                pg_is_in_recovery() AND pg_typeof(r.status)='text'::regtype
                AND pg_typeof(r.received_tli)='integer'::regtype
                AND pg_typeof(r.flushed_lsn)='pg_lsn'::regtype
                AND pg_typeof(r.checkpoint_tli)='integer'::regtype
                AND pg_typeof(r.system_identifier)='bigint'::regtype
                AND r.status='streaming' AND r.system_identifier=h.system_id
                AND r.received_tli=r.checkpoint_tli
                AND upper(lpad(to_hex(r.received_tli),8,'0'))=h.timeline
                AND h.database_name=current_database()
                AND h.database_oid=(SELECT oid::bigint FROM pg_database WHERE datname=current_database())
                AND h.marker=$1),false),
             coalesce(bool_and(r.flushed_lsn >= $2::text::pg_lsn
                 AND pg_last_wal_replay_lsn() >= $2::text::pg_lsn),false)
          FROM "{schema}"."{name}"() AS r CROSS JOIN replica_history h"#
    ))
}
