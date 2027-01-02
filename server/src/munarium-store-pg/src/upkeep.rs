// SPDX-License-Identifier: Apache-2.0
//! One connection of the process that requests never use. The heartbeat and
//! the run leases keep other Servers from taking this one for stopped, so
//! they must not wait behind the requests that hold the ordinary pool.
use sqlx::{
    pool::PoolConnection,
    postgres::{PgArguments, PgPoolOptions, PgQueryResult},
    query::{Query, QueryScalar},
    Connection, PgPool, Postgres,
};
use std::{future::Future, time::Duration};

/// Connections of the pool below.
pub const CONNECTIONS: u32 = 1;
/// Longest time that one statement may hold the connection.
pub const STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest wait for the connection: another statement and a new connection.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// A pool of exactly one connection with the connect options of `main`. It
/// opens with the first use, stays open and is replaced after an interruption.
pub fn pool(main: &PgPool) -> PgPool {
    PgPoolOptions::new()
        .max_connections(CONNECTIONS)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_lazy_with((*main.connect_options()).clone())
}

/// A statement that did not end leaves the connection in an unknown state, and
/// a database that no longer answers would keep it from the next user.
struct Held {
    connection: PoolConnection<Postgres>,
    ended: bool,
}

impl Drop for Held {
    fn drop(&mut self) {
        if !self.ended {
            self.connection.close_on_drop();
        }
    }
}

impl Held {
    async fn take(pool: &PgPool) -> sqlx::Result<Self> {
        Ok(Self {
            connection: pool.acquire().await?,
            ended: false,
        })
    }
}

async fn bounded<T>(statement: impl Future<Output = sqlx::Result<T>>) -> (bool, sqlx::Result<T>) {
    match tokio::time::timeout(STATEMENT_TIMEOUT, statement).await {
        Ok(result) => (true, result),
        Err(_) => {
            let text = "the database did not answer in time";
            let error = std::io::Error::new(std::io::ErrorKind::TimedOut, text);
            (false, Err(sqlx::Error::Io(error)))
        }
    }
}

/// Runs one statement. After [`STATEMENT_TIMEOUT`], or if the caller gives up
/// earlier, the connection is closed and the next statement opens another.
pub async fn execute(
    pool: &PgPool,
    query: Query<'_, Postgres, PgArguments>,
) -> sqlx::Result<PgQueryResult> {
    let mut held = Held::take(pool).await?;
    let (ended, result) = bounded(query.execute(&mut *held.connection)).await;
    held.ended = ended;
    result
}

/// As [`scalar`], in a transaction whose lock waits end before
/// [`STATEMENT_TIMEOUT`]. A statement that writes a row, which the one before
/// it may still hold, would otherwise wait on in PostgreSQL after it was given
/// up here, and each further one on another session.
pub(crate) async fn scalar_limiting_locks<T>(
    pool: &PgPool,
    query: QueryScalar<'_, Postgres, T, PgArguments>,
) -> sqlx::Result<T>
where
    T: Send + Unpin,
    (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
{
    let mut held = Held::take(pool).await?;
    let statements = async {
        let mut tx = held.connection.begin().await?;
        crate::session::limit_lock_waits(&mut tx, STATEMENT_TIMEOUT).await?;
        let value = query.fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(value)
    };
    let (ended, result) = bounded(statements).await;
    held.ended = ended;
    result
}

/// As [`execute`], for a statement that returns one value.
pub async fn scalar<T>(
    pool: &PgPool,
    query: QueryScalar<'_, Postgres, T, PgArguments>,
) -> sqlx::Result<T>
where
    T: Send + Unpin,
    (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
{
    let mut held = Held::take(pool).await?;
    let (ended, result) = bounded(query.fetch_one(&mut *held.connection)).await;
    held.ended = ended;
    result
}
