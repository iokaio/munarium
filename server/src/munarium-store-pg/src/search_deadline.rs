// SPDX-License-Identifier: Apache-2.0
//! The time that a request has left, as the limit of its search statements.
//!
//! PostgreSQL goes on with a statement when the request that sent it is over.
//! A statement of a search therefore runs in a transaction of its own with a
//! `statement_timeout` of the time left. A request with no deadline reads the
//! pool as before.

use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::time::{Duration, Instant};

use munarium_core::inference::REFUSAL_PREFIX;
use munarium_core::KernelError;
use sqlx::pool::PoolConnection;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

tokio::task_local! { static DEADLINE: Instant; }

const NO_TIME_LEFT: &str = "the request has no time left for this statement";
/// A limit that was worked out longer ago than this is set again before a
/// statement uses it.
const WAITED: Duration = Duration::from_millis(5);

/// The deadline of the searches that this task runs, if the request has one.
pub fn current() -> Option<Instant> {
    DEADLINE.try_with(|deadline| *deadline).ok()
}

/// Runs `future` with this deadline, or with an earlier one that is set.
pub async fn within<F: Future>(deadline: Instant, future: F) -> F::Output {
    let deadline = current().map_or(deadline, |set| set.min(deadline));
    // Boxed: the futures of a search are large, and each layer that held one
    // by value would need that much more stack.
    DEADLINE.scope(deadline, Box::pin(future)).await
}

/// Takes the deadline of this task into a task that it starts.
pub fn inherit<F: Future>(future: F) -> impl Future<Output = F::Output> {
    let deadline = current();
    async move {
        match deadline {
            Some(deadline) => DEADLINE.scope(deadline, Box::pin(future)).await,
            None => future.await,
        }
    }
}

/// Whether a statement with its own time limit may still start.
pub fn left_at_least(needed: Duration) -> bool {
    current().is_none_or(|deadline| deadline.saturating_duration_since(Instant::now()) >= needed)
}

fn no_time_left() -> sqlx::Error {
    sqlx::Error::Protocol(NO_TIME_LEFT.into())
}

/// Whether a statement was refused or ended because of the deadline. The limit
/// of a request is never shorter than its time left, so PostgreSQL cancels for
/// it only at or after the deadline. A `statement_timeout` of the role that
/// cancels sooner is not this; one that is reported after the deadline is, as
/// the request has no time left by then.
pub fn ran_out(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Protocol(message) => message == NO_TIME_LEFT,
        sqlx::Error::Database(database) => {
            database.code().as_deref() == Some("57014")
                && current().is_some_and(|deadline| Instant::now() >= deadline)
        }
        _ => false,
    }
}

/// The error of a search that ran out of time where no collection's plan names
/// the stage: the problem and status of today's deadline.
pub fn refused() -> KernelError {
    KernelError::Provider(format!(
        "{REFUSAL_PREFIX}stage=search state=unavailable reason=deadline"
    ))
}

pub fn is_refused(error: &KernelError) -> bool {
    matches!(error, KernelError::Provider(message)
        if message.ends_with("stage=search state=unavailable reason=deadline"))
}

/// Rounded up: a limit that is shorter than the time left would end a
/// statement before the deadline, and look like a fault of the database. At
/// most what `statement_timeout` takes: a gRPC caller can ask for more.
fn milliseconds_left(deadline: Instant) -> sqlx::Result<i32> {
    let left = deadline.saturating_duration_since(Instant::now());
    match left.is_zero() {
        true => Err(no_time_left()),
        false => Ok(i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)),
    }
}

/// Refuses when no time is left, and sets the limit again when it was worked
/// out at `since` and that is too long ago.
async fn still_limited(
    connection: &mut PgConnection,
    deadline: Instant,
    since: Instant,
) -> sqlx::Result<()> {
    let left = milliseconds_left(deadline)?;
    if since.elapsed() > WAITED {
        // Bound, so that one prepared statement serves every time left.
        sqlx::query(&limit("$1"))
            .persistent(crate::session::named())
            .bind(left)
            .execute(connection)
            .await?;
        milliseconds_left(deadline)?;
    }
    Ok(())
}

/// Before a later statement of a transaction of [`begin`], which was called at
/// `since`: each statement gets the whole `statement_timeout` anew.
pub async fn again(connection: &mut PgConnection, since: Instant) -> sqlx::Result<()> {
    match current() {
        Some(deadline) => still_limited(connection, deadline, since).await,
        None => Ok(()),
    }
}

/// For this transaction only. A lower limit of the database or its role stays.
fn limit(millis: impl std::fmt::Display) -> String {
    format!(
        "SELECT set_config('statement_timeout', LEAST(NULLIF((extract(epoch FROM
                current_setting('statement_timeout')::interval) * 1000)::bigint, 0),
                {millis})::text, true)"
    )
}

/// A transaction for statements of a search, limited to the time left.
pub async fn begin(pool: &PgPool) -> sqlx::Result<Transaction<'static, Postgres>> {
    let Some(deadline) = current() else {
        return pool.begin().await;
    };
    let first = format!("BEGIN; {}", limit(milliseconds_left(deadline)?));
    let started = Instant::now();
    let mut tx = tokio::time::timeout_at(deadline.into(), pool.begin_with(first))
        .await
        .map_err(|_| no_time_left())??;
    still_limited(&mut tx, deadline, started).await?;
    Ok(tx)
}

/// The connection for one statement of a search. Dropping a limited one rolls
/// its transaction back, which is enough for a read.
pub enum Reader {
    Free(PoolConnection<Postgres>),
    Limited(Transaction<'static, Postgres>),
}

pub async fn reader(pool: &PgPool) -> sqlx::Result<Reader> {
    match current() {
        None => Ok(Reader::Free(pool.acquire().await?)),
        Some(_) => Ok(Reader::Limited(begin(pool).await?)),
    }
}

impl Deref for Reader {
    type Target = PgConnection;

    fn deref(&self) -> &PgConnection {
        match self {
            Self::Free(connection) => connection,
            Self::Limited(transaction) => transaction,
        }
    }
}

impl DerefMut for Reader {
    fn deref_mut(&mut self) -> &mut PgConnection {
        match self {
            Self::Free(connection) => connection,
            Self::Limited(transaction) => transaction,
        }
    }
}
