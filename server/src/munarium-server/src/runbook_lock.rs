// SPDX-License-Identifier: Apache-2.0
//! One executor per run, across instances.
//!
//! A session lock on a connection of its own, which sends a statement every
//! few seconds. If this instance vanishes, PostgreSQL ends the silent
//! session and another instance can take the run.
//!
//! The lock can also be lost while this instance lives. The run then writes
//! nothing until it holds the lock again and its rows are as it left them.

use crate::runbooks_api::pool;
use crate::state::AppState;
use munarium_core::{KernelError, Result};
use munarium_store_pg::run_lock::{attempt, rows, Attempt, RunSession};
use sqlx::{PgPool, Postgres, Transaction};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout, Instant};

/// PostgreSQL gives the lock away after this much silence.
const SILENCE: Duration = Duration::from_secs(30);
/// A statement is due after one part of the limit, its answer within another:
/// 5 s + 5 s = 10 s until a loss is known, 20 s before the lock can go.
const PARTS: u32 = 6;
/// For one attempt to take the lock.
const ATTEMPT: Duration = Duration::from_secs(5);
/// A lost session can keep the lock for `SILENCE`. Wait a little longer.
const RETAKE: Duration = Duration::from_secs(45);

pub(crate) struct RunLock {
    shared: Arc<Shared>,
    keeper: tokio::task::JoinHandle<()>,
}

struct Shared {
    pool: PgPool,
    tenant: String,
    run: String,
    session: Mutex<Session>,
}

struct Session {
    /// `None` after a loss.
    held: Option<RunSession>,
    /// Every session this executor has tried with. A lost one can still
    /// have the lock.
    backends: Vec<i32>,
    part: Duration,
    /// The run's rows as this executor last read or wrote them.
    rows: String,
    /// False from a loss until the rows were compared.
    checked: bool,
    /// Another instance has the run. This is final.
    taken: bool,
}

enum Outcome {
    Mine,
    Waiting,
    Other,
}

impl RunLock {
    pub(crate) async fn acquire(state: &AppState, tenant: &str, run: &str) -> Result<Self> {
        let shared = Arc::new(Shared {
            pool: pool(state)?.clone(),
            tenant: tenant.into(),
            run: run.into(),
            session: Mutex::new(Session {
                held: None,
                backends: Vec::new(),
                part: SILENCE / PARTS,
                rows: String::new(),
                checked: false,
                taken: false,
            }),
        });
        {
            let mut session = shared.session.lock().await;
            if !matches!(shared.take(&mut session).await?, Outcome::Mine) {
                return Err(shared.locked());
            }
            session.rows = shared.read(&mut session).await?;
            session.checked = true;
        }
        let keeper = tokio::spawn({
            let shared = shared.clone();
            async move {
                loop {
                    let part = shared.session.lock().await.part;
                    sleep(part).await;
                    let mut session = shared.session.lock().await;
                    if !shared.answers(&mut session).await && !session.taken {
                        // Take it back early. The next checkpoint decides
                        // whether the run may go on.
                        let _ = timeout(ATTEMPT, shared.take(&mut session)).await;
                    }
                }
            }
        });
        Ok(Self { shared, keeper })
    }

    /// Wait until the run may write: the lock is held, and nobody else has
    /// worked on the run since this executor last did.
    pub(crate) async fn hold(&self) -> Result<()> {
        let shared = &self.shared;
        let mut session = shared.session.lock().await;
        if shared.answers(&mut session).await && session.checked {
            return Ok(());
        }
        let deadline = Instant::now() + RETAKE;
        while session.held.is_none() {
            if session.taken {
                return Err(shared.locked());
            }
            let part = session.part;
            match timeout(ATTEMPT, shared.take(&mut session)).await {
                Ok(Ok(Outcome::Mine)) => break,
                // It may only have looked at the run. Wait for the lock, but
                // not once the rows differ.
                Ok(Ok(Outcome::Other))
                    if Instant::now() >= deadline || shared.changed(&session).await =>
                {
                    session.taken = true;
                }
                _ if Instant::now() >= deadline => {
                    return Err(KernelError::Storage(
                        "the run lock was lost and could not be taken again".into(),
                    ))
                }
                _ => sleep(part.min(Duration::from_secs(1))).await,
            }
        }
        if shared.read(&mut session).await? != session.rows {
            session.taken = true;
            session.held = None;
            return Err(shared.locked());
        }
        session.checked = true;
        Ok(())
    }

    /// Commit a checkpoint if the lock is still held, otherwise roll it back
    /// and return false. `rows` has locked the run row before the answer. If
    /// the commit takes longer than the lock lasts, the next instance waits
    /// for it before it reads the run.
    pub(crate) async fn commit(&self, mut tx: Transaction<'_, Postgres>) -> Result<bool> {
        let rows = rows(&mut tx, self.run()).await.map_err(storage)?;
        let mut session = self.shared.session.lock().await;
        if !self.shared.answers(&mut session).await || !session.checked {
            tx.rollback().await.map_err(storage)?;
            return Ok(false);
        }
        tx.commit().await.map_err(storage)?;
        session.rows = rows;
        Ok(true)
    }

    /// Release before replying. The next caller may arrive before PostgreSQL
    /// sees a closed socket.
    pub(crate) async fn release(self) {
        let mut session = self.shared.session.lock().await;
        let Some(held) = session.held.take() else {
            return;
        };
        let unlock = held.unlock(self.run());
        if !matches!(timeout(Duration::from_secs(5), unlock).await, Ok(Ok(true))) {
            tracing::warn!("could not confirm run lock release, closing the detached connection");
        }
    }

    /// The tenant and the run.
    pub(crate) fn run(&self) -> (&str, &str) {
        self.shared.key()
    }

    #[cfg(test)]
    pub(crate) async fn backend(&self) -> i32 {
        *self.shared.session.lock().await.backends.last().unwrap()
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        self.keeper.abort();
    }
}

impl Shared {
    fn key(&self) -> (&str, &str) {
        (&self.tenant, &self.run)
    }

    async fn take(&self, session: &mut Session) -> Result<Outcome> {
        let conn = crate::waits::DATABASE
            .checkout(&self.pool)
            .await
            .map_err(storage)?
            .detach();
        let tried = attempt(conn, self.key(), SILENCE, &mut session.backends);
        Ok(match tried.await.map_err(storage)? {
            Attempt::Mine(held) => {
                session.part = held.limit / PARTS;
                session.held = Some(held);
                Outcome::Mine
            }
            Attempt::Waiting => Outcome::Waiting,
            Attempt::Other => Outcome::Other,
        })
    }

    async fn answers(&self, session: &mut Session) -> bool {
        let Some(held) = session.held.as_mut() else {
            return false;
        };
        if matches!(timeout(session.part, held.ping()).await, Ok(Ok(()))) {
            return true;
        }
        tracing::warn!(
            run_id = %self.run,
            "run lock connection lost, the run writes nothing until it has the lock again"
        );
        session.held = None;
        session.checked = false;
        false
    }

    /// False as well if the database does not answer in time.
    async fn changed(&self, session: &Session) -> bool {
        let look = async {
            let mut conn = self.pool.acquire().await?;
            rows(&mut conn, self.key()).await
        };
        matches!(timeout(ATTEMPT, look).await, Ok(Ok(now)) if now != session.rows)
    }

    async fn read(&self, session: &mut Session) -> Result<String> {
        let lost = || KernelError::Storage("the run lock was lost".into());
        let held = session.held.as_mut().ok_or_else(lost)?;
        // This may wait for the last commit of the instance before.
        let answer = match timeout(RETAKE, held.rows(self.key())).await {
            Ok(answer) => answer.map_err(storage),
            Err(_) => Err(lost()),
        };
        if answer.is_err() {
            session.held = None;
            session.checked = false;
        }
        answer
    }

    fn locked(&self) -> KernelError {
        let run = &self.run;
        KernelError::InvalidInput(format!(
            "{}run '{run}' is already executing on another instance; poll GET /v1/runs/{run} and retry when it settles",
            crate::error::RUN_LOCKED_PREFIX
        ))
    }
}

fn storage(error: sqlx::Error) -> KernelError {
    KernelError::Storage(error.to_string())
}
