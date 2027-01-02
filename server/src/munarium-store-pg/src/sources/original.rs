// SPDX-License-Identifier: Apache-2.0
//! Stage original bytes on one connection. No connection is lent to the
//! response body. Unfinished reads close their connection on cancellation.
use crate::storage_err;
use munarium_core::sources::POSTGRES_SOURCE_LIMIT;
use munarium_core::{
    sources::{
        check_source_window, SourceKey, SourceReadError, SourceReadResult, SourceReceiver,
        SOURCE_WINDOW,
    },
    KernelError,
};
use sqlx::{pool::PoolConnection, Connection, PgConnection, PgPool, Postgres};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
    time::{sleep, timeout, timeout_at, Instant},
};

const WAIT: Duration = Duration::from_secs(15);
const READ_LIMIT: Duration = Duration::from_secs(15);
// A live queue head polls every 25 ms. Allow 200 missed polls before
// PostgreSQL disconnects a silent session and releases its session lock.
const ADMISSION_IDLE: Duration = Duration::from_secs(5);

pub(super) struct Admission {
    turn: Mutex<()>,
    bytes: Semaphore,
    connections: Arc<Semaphore>,
}

impl Admission {
    pub(super) fn new(pool: &PgPool) -> Self {
        // The server shares one PgSourceStore. Keep at least half of the
        // pool for other work. Server pools have at least two connections.
        let capacity = (pool.options().get_max_connections() / 2).max(1);
        Self {
            turn: Mutex::new(()),
            bytes: Semaphore::new(POSTGRES_SOURCE_LIMIT as usize),
            connections: Arc::new(Semaphore::new(capacity as usize)),
        }
    }

    /// Large reads and writes together leave half of the pool to other work.
    /// The rest of an upload needs connections while its copy is open.
    pub(super) async fn connection(&self) -> Option<OwnedSemaphorePermit> {
        self.connections.clone().acquire_owned().await.ok()
    }

    pub(super) async fn stage(
        &self,
        pool: &PgPool,
        key: &SourceKey,
        len: u64,
        sink: &mut dyn SourceReceiver,
    ) -> SourceReadResult {
        if len > POSTGRES_SOURCE_LIMIT {
            return Err(SourceReadError::Integrity);
        }
        // One FIFO and one deadline. Only its head can acquire a connection
        // and enter the database queue. New small reads cannot pass it.
        let deadline = Instant::now() + WAIT;
        let turn = timeout_at(deadline, self.turn.lock())
            .await
            .map_err(|_| SourceReadError::Busy)?;
        let (_bytes, _connection, conn) = timeout_at(deadline, async {
            let bytes = self
                .bytes
                .acquire_many(len as u32)
                .await
                .map_err(|_| SourceReadError::Busy)?;
            let connection = self
                .connections
                .acquire()
                .await
                .map_err(|_| SourceReadError::Busy)?;
            let conn = pool.acquire().await.map_err(read_error)?;
            Ok::<_, SourceReadError>((bytes, connection, conn))
        })
        .await
        .map_err(|_| SourceReadError::Busy)??;
        let mut reading = Reading(Some(conn));
        let conn = reading.0.as_mut().ok_or(SourceReadError::Busy)?;
        let mut tx = timeout_at(deadline, conn.begin())
            .await
            .map_err(|_| SourceReadError::Busy)?
            .map_err(admission_error)?;
        timeout_at(deadline, register(&mut tx, len))
            .await
            .map_err(|_| SourceReadError::Busy)??;
        drop(turn);
        timeout(READ_LIMIT, async {
            read(&mut tx, key, len, sink).await?;
            tx.commit().await.map_err(read_error)
        })
        .await
        .map_err(|_| SourceReadError::StageTimeout)?
        .map_err(|error| match error {
            // A stricter database timeout can fire before the staging clock.
            SourceReadError::Busy => SourceReadError::StageTimeout,
            other => other,
        })?;
        drop(reading.0.take());
        Ok(())
    }
}

// A dropped fetch can leave unread results on the socket. Detach only on
// failure or cancellation. The normal path returns a clean pooled connection.
struct Reading(Option<PoolConnection<Postgres>>);

impl Drop for Reading {
    fn drop(&mut self) {
        if let Some(conn) = self.0.take() {
            drop(conn.detach());
        }
    }
}

fn admission_error(error: sqlx::Error) -> SourceReadError {
    // A server idle timeout can arrive as 25P03 or just a closed socket.
    // No bytes have been staged at this point.
    if matches!(error, sqlx::Error::Io(_)) {
        return SourceReadError::Busy;
    }
    read_error(error)
}

fn read_error(error: sqlx::Error) -> SourceReadError {
    if let sqlx::Error::Database(db) = &error {
        if matches!(db.code().as_deref(), Some("55P03" | "57014" | "25P03")) {
            return SourceReadError::Busy;
        }
    }
    if matches!(error, sqlx::Error::PoolTimedOut) {
        return SourceReadError::Busy;
    }
    storage_err(error).into()
}

async fn admission_limits(conn: &mut PgConnection) -> Result<i64, SourceReadError> {
    // Statement timeouts bound active lock waits but cannot interrupt a
    // blocked socket write. On Linux also bound unacknowledged TCP data.
    // All changes are local to this transaction and preserve tighter limits.
    let stage_ms = READ_LIMIT.as_millis() as i64;
    sqlx::query(
        "SELECT set_config(name, least(nullif(setting::bigint, 0), $1)::text, true)
           FROM pg_settings WHERE name = 'statement_timeout'
              OR (name = 'tcp_user_timeout' AND inet_client_addr() IS NOT NULL
                  AND version() LIKE '%linux%')",
    )
    .bind(stage_ms)
    .execute(&mut *conn)
    .await
    .map_err(admission_error)?;
    let stage_idle_ms: i64 = sqlx::query_scalar(
        "SELECT least(nullif(setting::bigint, 0), $1),
                set_config(name, least(nullif(setting::bigint, 0), $2)::text, true)
           FROM pg_settings WHERE name = 'idle_in_transaction_session_timeout'",
    )
    .bind(stage_ms)
    .bind(ADMISSION_IDLE.as_millis() as i64)
    .fetch_one(&mut *conn)
    .await
    .map_err(admission_error)?;
    Ok(stage_idle_ms)
}

// Across replicas the head holds the registration lock until its bytes
// fit. A separate shared transaction lock records the exact length. One
// row in pg_locks per backend counts simultaneous equal-length reads.
// Commit, rollback or disconnect removes the grant. The session mutex must
// be released before staging, so discard the connection on every error.
async fn register(conn: &mut PgConnection, len: u64) -> SourceReadResult {
    let stage_idle_ms = admission_limits(conn).await?;
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('munarium:original-read', 0))")
        .execute(&mut *conn)
        .await
        .map_err(admission_error)?;
    loop {
        let used: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(objid::bigint), 0)::bigint FROM pg_locks
              WHERE locktype='advisory' AND classid=hashtext('munarium:original-bytes')::oid
                AND objsubid=2 AND granted AND mode='ShareLock'
                AND database=(SELECT oid FROM pg_database WHERE datname=current_database())",
        )
        .fetch_one(&mut *conn)
        .await
        .map_err(admission_error)?;
        if used <= (POSTGRES_SOURCE_LIMIT - len) as i64 {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtext('munarium:original-bytes'), $1)")
        .bind(len as i32)
        .execute(&mut *conn)
        .await
        .map_err(admission_error)?;
    // A slow receiver can hold the last window while PostgreSQL is
    // already idle. Give it the staging budget once admission ends.
    let released: bool = sqlx::query_scalar(
        "SELECT pg_advisory_unlock(hashtextextended('munarium:original-read', 0)),
                set_config('idle_in_transaction_session_timeout', $1::bigint::text, true)",
    )
    .bind(stage_idle_ms)
    .fetch_one(&mut *conn)
    .await
    .map_err(admission_error)?;
    if !released {
        return Err(KernelError::Storage("original read admission interrupted".into()).into());
    }
    Ok(())
}

async fn read(
    conn: &mut PgConnection,
    key: &SourceKey,
    len: u64,
    sink: &mut dyn SourceReceiver,
) -> SourceReadResult {
    // OFFSET 0 keeps expansion outside the series loop. Applying substring
    // to a compressed datum for each offset would decompress each prefix again.
    let mut rows = sqlx::query_as::<_, (i32, i32, Vec<u8>)>(
        "SELECT src.total, part.pos, substring(src.raw FROM part.pos + 1 FOR $3)
           FROM (SELECT octet_length(bytes) AS total,
                        CASE WHEN octet_length(bytes) != $4 THEN ''::bytea
                             WHEN pg_column_compression(bytes) IS NOT NULL
                             THEN bytes || ''::bytea ELSE bytes END AS raw
                   FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2 OFFSET 0) AS src
          CROSS JOIN LATERAL generate_series(0, greatest(0, src.total - 1), $3) AS part(pos)",
    )
    .bind(&key.tenant)
    .bind(key.blob_name())
    .bind(SOURCE_WINDOW as i32)
    .bind(len as i32)
    .fetch(&mut *conn);
    let mut next = 0;
    let mut found = false;
    while let Some(row) = std::future::poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let (total, offset, bytes) = row.map_err(read_error)?;
        if found && next == len {
            return Err(SourceReadError::Integrity);
        }
        check_source_window(len, next, total as u64, offset as u64, bytes.len())?;
        found = true;
        next += bytes.len() as u64;
        sink.receive(offset as u64, bytes).await?;
    }
    drop(rows);
    if !found {
        return Err(KernelError::NotFound {
            kind: "source blob",
            id: key.blob_name(),
        }
        .into());
    }
    if next != len {
        return Err(SourceReadError::Integrity);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn original_read_limits_respect_the_operator_and_expire_with_the_transaction() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("UNAVAILABLE: original read limits require PostgreSQL");
            return;
        };
        let mut conn = PgConnection::connect(&url).await.unwrap();
        for (setting, admission, staging) in
            [(0, 5000, 15000), (500, 500, 500), (30000, 5000, 15000)]
        {
            sqlx::query("SELECT set_config('idle_in_transaction_session_timeout', $1, false)")
                .bind(setting.to_string())
                .execute(&mut conn)
                .await
                .unwrap();
            let mut tx = conn.begin().await.unwrap();
            assert_eq!(admission_limits(&mut tx).await.unwrap(), staging);
            let actual: i32 = sqlx::query_scalar(
                "SELECT setting::int FROM pg_settings WHERE name='idle_in_transaction_session_timeout'",
            ).fetch_one(&mut *tx).await.unwrap();
            assert_eq!(actual, admission);
            tx.rollback().await.unwrap();
        }
    }
}
