// SPDX-License-Identifier: Apache-2.0
//! Optional physical standby reads. The decision on the primary names the
//! data and a lower replay bound. No decision or release check uses this pool.

use crate::{
    metered::{Attempt, Meter, RowMeter},
    FactError,
};
use munarium_core::{
    ledger::FactQuery,
    types::{Claim, Seq},
};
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

/// The longest that a read on a standby may take.
pub const ATTEMPT: Duration = Duration::from_millis(250);
/// The cap that `attempt` puts on each statement. One that was sent at the end
/// of an attempt runs on for up to this long.
pub const STATEMENT_CAP: Duration = Duration::from_millis(200);
const PAUSE: Duration = Duration::from_secs(1);

/// Uncorrelated subquery, evaluated under the decision snapshot. The
/// insert position covers every commit already visible to this statement.
// Keep the WAL read outside the marker lookup. Even if there is no matching
// marker, recovery must fail the decision instead of returning a null proof.
pub const ADMISSION: &str = "(SELECT jsonb_build_array(
    (SELECT h.marker FROM replica_history h
     JOIN server_installation i USING (singleton,installation_id,recovery_epoch)
     WHERE h.database_name=current_database()
       AND h.database_oid=(SELECT oid::bigint FROM pg_database WHERE datname=current_database())
       AND h.timeline=left(pg_walfile_name(pg_current_wal_insert_lsn()),8)),
    pg_current_wal_insert_lsn()::text)) AS replica_position";

#[derive(Clone)]
pub struct LogPosition {
    marker: Uuid,
    lsn: String,
}

type Identity = (i64, String, i64, String);

/// Only errors of an optional capability justify a second admission.
/// A lost connection, timeout or overload must keep its original error.
pub fn proof_unavailable(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|db| matches!(db.code().as_deref(), Some("42501" | "42883" | "42P01")))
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
struct Gate {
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
    Permission,
    Unvalidated,
    Decode,
    SlowVersion,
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

const FACT_EVENTS: [&str; 13] = [
    "fact_read",
    "fact_fallback_lag",
    "fact_fallback_history",
    "fact_fallback_unavailable",
    "fact_fallback_connection",
    "fact_fallback_timeout",
    "fact_fallback_paused",
    "fact_probe",
    "fact_fallback_disabled",
    "fact_fallback_permission",
    "fact_fallback_unvalidated",
    "fact_fallback_decode",
    "fact_fallback_slow_version",
];

enum Statement<'a> {
    Words(Query<'a, Postgres, PgArguments>),
    /// Tenant, tables with the claims, chain and question.
    Facts(
        &'a str,
        &'a str,
        &'a [(String, Seq)],
        &'a FactQuery,
        Meter<'a>,
    ),
}

// Tenant, leaf version and whether the query is scoped. Never retain a scope.
type Version = (String, String, bool);

impl Statement<'_> {
    fn unlimited_version(&self) -> Option<Version> {
        match self {
            Self::Facts(tenant, _, bounds, q, _) if q.limit.is_none() => bounds
                .last()
                .map(|(leaf, _)| ((*tenant).to_owned(), leaf.clone(), q.scope_prefix.is_some())),
            _ => None,
        }
    }
}

// A hint only. Forgetting a version can cost one more standby attempt.
// Allow one entry per 200 ms statement timeout over the entire interval.
const SLOW_FOR: Duration = Duration::from_secs(60);

struct SlowVersions {
    limit: usize,
    until: std::collections::HashMap<Version, Instant>,
}

impl SlowVersions {
    fn new(connections: u32) -> Self {
        Self {
            limit: (connections as usize).saturating_mul((SLOW_FOR.as_millis() / 200) as usize),
            until: Default::default(),
        }
    }

    fn contains(&mut self, key: &Version, now: Instant) -> bool {
        match self.until.get(key) {
            Some(&expires) if now < expires => true,
            Some(_) => {
                self.until.remove(key);
                false
            }
            None => false,
        }
    }

    fn record_timeout(&mut self, key: Version, phase: Phase, now: Instant) -> Phase {
        // Decoding a long result can exhaust the budget before the
        // next await, which is the final recovery check.
        if matches!(phase, Phase::Data | Phase::Finish) {
            self.remember(key, now);
            Phase::Data
        } else {
            phase
        }
    }

    fn remember(&mut self, key: Version, now: Instant) {
        if self.limit == 0 {
            return;
        }
        if self.until.len() == self.limit && !self.until.contains_key(&key) {
            if let Some(oldest) = self
                .until
                .iter()
                .min_by_key(|(_, time)| **time)
                .map(|(k, _)| k.clone())
            {
                self.until.remove(&oldest);
            }
        }
        self.until.insert(key, now + SLOW_FOR);
    }
}

enum Answer {
    Words(Vec<PgRow>),
    Facts(Vec<Claim>),
    /// The meter had no room for the next fact.
    Refused,
}

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    Connect,
    Proof,
    Data,
    Finish,
}

#[derive(Default)]
struct Health {
    shared: Gate,
    facts: Gate,
    words: Gate,
}

impl Gate {
    fn paused(&self, now: Instant) -> bool {
        self.retry.is_some_and(|after| now < after)
    }

    fn reserve(&mut self, now: Instant) -> bool {
        // A cancelled probe leaves a bounded pause.
        if self.retry.is_some() {
            self.retry = Some(now + PAUSE);
            return true;
        }
        false
    }

    fn success(&mut self, probe: bool, now: Instant) {
        self.last_read = Some(now);
        if probe {
            self.retry = None;
        }
    }

    fn failure(&mut self, probe: bool, force: bool, now: Instant) {
        if probe
            || force
            || self
                .last_read
                .is_none_or(|last| now.duration_since(last) >= PAUSE)
        {
            self.retry = Some(now + PAUSE);
        }
    }
}

#[derive(Clone, Copy)]
struct Ticket {
    shared: bool,
    local: bool,
    facts: bool,
}

impl Health {
    fn enter(&mut self, facts: bool, now: Instant) -> Option<Ticket> {
        let route = if facts {
            &mut self.facts
        } else {
            &mut self.words
        };
        if self.shared.paused(now) || route.paused(now) {
            return None;
        }
        Some(Ticket {
            shared: self.shared.reserve(now),
            local: route.reserve(now),
            facts,
        })
    }

    fn finish(&mut self, ticket: Ticket, phase: Phase, error: Option<Event>, now: Instant) {
        let route = if ticket.facts {
            &mut self.facts
        } else {
            &mut self.words
        };
        match error {
            None => {
                self.shared.success(ticket.shared, now);
                route.success(ticket.local, now);
            }
            Some(reason) if phase == Phase::Data && !matches!(reason, Event::Connection) => {
                // Proof succeeded. Only this statement's route can pause.
                self.shared.success(ticket.shared, now);
                route.failure(
                    ticket.local,
                    ticket.facts && !matches!(reason, Event::Timeout),
                    now,
                );
            }
            Some(reason) => self.shared.failure(
                ticket.shared,
                matches!(reason, Event::History | Event::Connection),
                now,
            ),
        }
    }
}

impl Health {
    /// The caller had no room for the rows. The proof succeeded, but this says
    /// nothing about the statement. A probe of its route is still due.
    fn refused(&mut self, ticket: Ticket, now: Instant) {
        self.shared.success(ticket.shared, now);
        if ticket.local {
            self.facts.retry = Some(now);
        }
    }
}

pub struct ReplicaReads {
    backend: Option<(PgPool, String)>,
    identity: OnceLock<Identity>,
    marker: OnceLock<Uuid>,
    disabled: AtomicBool,
    health: Mutex<Health>,
    slow: Mutex<SlowVersions>,
    fact_counts: [AtomicU64; FACT_EVENTS.len()],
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
            slow: Mutex::new(SlowVersions::new(connections)),
            counts: Default::default(),
            fact_counts: Default::default(),
        });
        if reads.backend.is_none() {
            reads.disable();
        }
        reads
    }

    fn count(&self, event: Event) {
        self.counts[event as usize].fetch_add(1, Ordering::Relaxed);
    }

    fn record(&self, facts: bool, event: Event) {
        if !facts {
            self.count(event);
            return;
        }
        let previous = self.fact_counts[event as usize].fetch_add(1, Ordering::Relaxed);
        if matches!(event, Event::Permission) && previous == 0 {
            tracing::warn!(
                "Standby denied the claims read. Check SELECT on claims for the read role."
            );
        }
    }

    pub fn counters(&self) -> impl Iterator<Item = (&'static str, u64)> + '_ {
        EVENTS
            .into_iter()
            .zip(self.counts.iter().map(|v| v.load(Ordering::Relaxed)))
            .chain(
                FACT_EVENTS
                    .into_iter()
                    .zip(self.fact_counts.iter().map(|v| v.load(Ordering::Relaxed))),
            )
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
                reads.identify(conn).await
            })
        })
    }

    async fn identify(&self, conn: &mut sqlx::PgConnection) -> sqlx::Result<()> {
        if self.enabled() {
            let id = sqlx::query_as::<_, Identity>(
                "SELECT (pg_catalog.pg_control_system()).system_identifier, current_database()::text,
                  oid::bigint, left(pg_walfile_name(pg_current_wal_insert_lsn()),8)
                  FROM pg_catalog.pg_database WHERE datname=current_database()",
            )
            .fetch_one(conn)
            .await;
            match id {
                Ok(id) if self.identity.get_or_init(|| id.clone()) == &id => {}
                Ok(_) => self.disable(),
                Err(error) if proof_unavailable(&error) => {
                    tracing::warn!("Primary identity unavailable, using the primary for all reads");
                    self.disable();
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Check the two addresses before migrating or writing a marker. The
    /// postmaster start time distinguishes running clusters even when a role
    /// cannot read the system identifier. The pooler must serve one writer.
    pub(crate) async fn check_writer_pair(
        direct: &PgPool,
        pooled: &PgPool,
        reads: Option<&Self>,
    ) -> munarium_core::Result<()> {
        async fn writer(
            conn: &mut sqlx::PgConnection,
        ) -> sqlx::Result<Option<(String, i64, String)>> {
            sqlx::query_as(
                "SELECT current_database()::text, oid::bigint,
                        extract(epoch from pg_postmaster_start_time())::text
                   FROM pg_catalog.pg_database WHERE datname=current_database()
                    AND NOT pg_is_in_recovery() AND NOT current_setting('transaction_read_only')::boolean",
            )
            .fetch_optional(conn)
            .await
        }
        let mut direct = direct.acquire().await.map_err(crate::connect_err)?;
        let mut pooled = pooled.acquire().await.map_err(crate::connect_err)?;
        let target = writer(&mut direct).await.map_err(crate::connect_err)?;
        if target.is_none() || target != writer(&mut pooled).await.map_err(crate::connect_err)? {
            return Err(munarium_core::KernelError::InvalidInput(
                "MUNARIUM_DATABASE_URL (pooler) and MUNARIUM_DATABASE_DIRECT_URL must reach the same writable PostgreSQL primary and database".into(),
            ));
        }
        if let Some(reads) = reads {
            reads
                .identify(&mut direct)
                .await
                .map_err(crate::connect_err)?;
        }
        Ok(())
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
        match self
            .execute(Some(position), Statement::Words(query))
            .await?
        {
            Answer::Words(rows) => Some(rows),
            Answer::Facts(_) | Answer::Refused => None,
        }
    }

    /// `None` leaves the read to the primary, and nothing stays counted for it.
    /// A refusal is the answer: the primary would find no more room.
    pub(crate) async fn fetch_facts(
        &self,
        position: Option<&LogPosition>,
        tenant: &str,
        claims: &str,
        chain: &[(String, Seq)],
        q: &FactQuery,
        meter: Meter<'_>,
    ) -> Option<Result<Vec<Claim>, FactError>> {
        let attempt = meter.map(Attempt::new);
        let meter = attempt.as_ref().map(|a| a as &dyn RowMeter);
        match self
            .execute(position, Statement::Facts(tenant, claims, chain, q, meter))
            .await?
        {
            Answer::Facts(rows) => {
                if let Some(attempt) = &attempt {
                    attempt.keep();
                }
                Some(Ok(rows))
            }
            Answer::Refused => Some(Err(FactError::Refused)),
            Answer::Words(_) => None,
        }
    }

    fn health(&self) -> std::sync::MutexGuard<'_, Health> {
        self.health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn slow(&self) -> std::sync::MutexGuard<'_, SlowVersions> {
        self.slow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn execute(
        &self,
        position: Option<&LogPosition>,
        statement: Statement<'_>,
    ) -> Option<Answer> {
        let facts = matches!(statement, Statement::Facts(..));
        let Some(position) =
            position.filter(|p| self.enabled() && self.marker.get() == Some(&p.marker))
        else {
            if facts {
                self.record(true, Event::Disabled);
            }
            return None;
        };
        let version = statement.unlimited_version();
        if version
            .as_ref()
            .is_some_and(|key| self.slow().contains(key, Instant::now()))
        {
            self.record(true, Event::SlowVersion);
            return None;
        }
        let Some(ticket) = self.health().enter(facts, Instant::now()) else {
            self.record(facts, Event::Paused);
            return None;
        };
        if ticket.shared || ticket.local {
            self.record(facts, Event::Probe);
        }
        let mut phase = Phase::Connect;
        let result = tokio::time::timeout(ATTEMPT, self.attempt(position, statement, &mut phase))
            .await
            .unwrap_or(Err(if phase == Phase::Connect {
                Event::Connection
            } else {
                Event::Timeout
            }));
        let now = Instant::now();
        let error = result.as_ref().err().copied();
        if let (Some(key), Some(Event::Timeout)) = (version, error) {
            phase = self.slow().record_timeout(key, phase, now);
        }
        if matches!(result, Ok(Answer::Refused)) {
            self.health().refused(ticket, now);
        } else {
            self.health().finish(ticket, phase, error, now);
        }
        match result {
            Ok(Answer::Refused) => Some(Answer::Refused),
            Ok(rows) if self.enabled() => {
                self.record(facts, Event::Read);
                Some(rows)
            }
            Ok(_) => {
                if facts {
                    self.record(true, Event::Disabled);
                }
                None
            }
            Err(reason) => {
                self.record(facts, reason);
                None
            }
        }
    }

    async fn attempt(
        &self,
        position: &LogPosition,
        statement: Statement<'_>,
        phase: &mut Phase,
    ) -> Result<Answer, Event> {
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
            *phase = Phase::Proof;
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
            *phase = Phase::Data;
            let rows = match statement {
                Statement::Words(query) => {
                    Answer::Words(query.fetch_all(&mut *tx).await.map_err(data_error)?)
                }
                Statement::Facts(tenant, claims, bounds, q, meter) => {
                    match crate::facts_up_to(&mut tx, tenant, claims, bounds, q, meter).await {
                        Ok(Some(claims)) => Answer::Facts(claims),
                        Ok(None) => return Err(Event::Unvalidated),
                        // The connection closes, because rows are still on it.
                        Err(FactError::Refused) => return Ok(Answer::Refused),
                        Err(FactError::Decode(_)) => return Err(Event::Decode),
                        Err(FactError::Driver(e))
                            if e.as_database_error()
                                .is_some_and(|db| db.code().as_deref() == Some("42501")) =>
                        {
                            return Err(Event::Permission)
                        }
                        Err(FactError::Driver(e)) => return Err(data_error(e)),
                    }
                }
            };
            *phase = Phase::Finish;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_denial_releases_shared_probe() {
        let mut state = Health::default();
        let now = Instant::now();
        let first = state.enter(false, now).unwrap();
        state.finish(first, Phase::Connect, Some(Event::Connection), now);
        assert!(state.enter(true, now).is_none());
        let retry = now + PAUSE;
        let probe = state.enter(true, retry).unwrap();
        assert!(probe.shared);
        assert!(state.enter(false, retry).is_none());
        state.finish(probe, Phase::Data, Some(Event::Permission), retry);
        assert!(!state.enter(false, retry).unwrap().shared);
        assert!(state.enter(true, retry).is_none());
        let next = state.enter(true, retry + PAUSE).unwrap();
        assert!(next.local && !next.shared);
        state.finish(next, Phase::Data, Some(Event::Unvalidated), retry + PAUSE);
        assert!(state.enter(true, retry + PAUSE).is_none());
    }

    #[test]
    fn a_refusal_neither_pauses_nor_clears_the_facts_route() {
        let mut state = Health::default();
        let start = Instant::now();
        let first = state.enter(true, start).unwrap();
        state.finish(first, Phase::Data, Some(Event::Permission), start);
        let retry = start + PAUSE;
        let probe = state.enter(true, retry).unwrap();
        assert!(probe.local);
        state.refused(probe, retry);
        assert!(state.enter(true, retry).unwrap().local);
        assert!(state.facts.last_read.is_none());
    }

    #[test]
    fn statement_timeouts_pause_only_the_slow_route() {
        for slow in [false, true] {
            let mut state = Health::default();
            let start = Instant::now();
            let first = state.enter(slow, start).unwrap();
            state.finish(first, Phase::Finish, None, start);
            let now = start + PAUSE;
            let busy = state.enter(!slow, now).unwrap();
            state.finish(busy, Phase::Finish, None, now);
            let late = state.enter(slow, now).unwrap();
            state.finish(late, Phase::Data, Some(Event::Timeout), now);
            assert!(state.enter(slow, now).is_none());
            assert!(state.enter(!slow, now).is_some());
        }
    }

    #[test]
    fn slow_versions_expire_and_do_not_cross_tenants_or_limits() {
        let chain = vec![("root".into(), 5), ("leaf".into(), 10)];
        let q = FactQuery::default();
        let key = Statement::Facts("a", "claims", &chain, &q, None)
            .unlimited_version()
            .unwrap();
        let other = Statement::Facts("b", "claims", &chain, &q, None)
            .unlimited_version()
            .unwrap();
        let limited = FactQuery {
            limit: Some(1),
            ..Default::default()
        };
        assert!(Statement::Facts("a", "claims", &chain, &limited, None)
            .unlimited_version()
            .is_none());
        let mut slow = SlowVersions {
            limit: 4,
            until: Default::default(),
        };
        let now = Instant::now();
        slow.remember(key.clone(), now);
        assert!(slow.contains(&key, now));
        assert!(!slow.contains(&other, now));
        let scoped = FactQuery {
            scope_prefix: Some("part".into()),
            ..Default::default()
        };
        assert!(!slow.contains(
            &Statement::Facts("a", "claims", &chain, &scoped, None)
                .unlimited_version()
                .unwrap(),
            now
        ));
        assert!(!slow.contains(&("a".into(), "root".into(), false), now));
        assert!(!slow.contains(&key, now + SLOW_FOR));
        slow.remember(key.clone(), now + SLOW_FOR);
        for n in 1..=4 {
            slow.remember(
                ("a".into(), n.to_string(), false),
                now + SLOW_FOR + Duration::from_secs(n),
            );
        }
        assert_eq!(slow.until.len(), 4);
        assert!(!slow.contains(&key, now + SLOW_FOR + Duration::from_secs(5)));
        assert_eq!(SlowVersions::new(2).limit, 600);
    }

    #[test]
    fn unlimited_timeouts_after_decoding_pause_facts_only() {
        let mut state = Health::default();
        let mut slow = SlowVersions::new(1);
        let start = Instant::now();
        let first = state.enter(true, start).unwrap();
        state.finish(first, Phase::Finish, None, start);
        for (leaf, elapsed, phase) in [
            ("one", PAUSE / 2, Phase::Data),
            ("two", PAUSE, Phase::Finish),
        ] {
            let now = start + elapsed;
            let ticket = state.enter(true, now).unwrap();
            let key = ("a".into(), leaf.into(), false);
            let phase = slow.record_timeout(key.clone(), phase, now);
            state.finish(ticket, phase, Some(Event::Timeout), now);
            assert!(slow.contains(&key, now));
            assert_eq!(state.enter(true, now).is_some(), elapsed < PAUSE);
            assert!(state.enter(false, now).is_some());
        }
    }
}
