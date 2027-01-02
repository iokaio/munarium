// SPDX-License-Identifier: Apache-2.0
//! The automatic vocabulary work of all tenants, shared by all Servers.
//!
//! `munarium_store_pg::vocabulary_turns` gives the turns of the tenants.
use super::automatic_batch;
use crate::state::AppState;
pub(super) use munarium_store_pg::vocabulary_turns::{take, Turn, LOOK};
use sqlx::PgPool;
use std::{
    sync::{atomic::Ordering, Arc, Weak},
    time::Duration,
};
use tokio::task::JoinSet;

/// Time until a Server without work asks again which tenants are due.
const IDLE: Duration = Duration::from_secs(5);

async fn work(state: Arc<AppState>, pool: PgPool, turn: Turn) {
    let more = match automatic_batch(&state, &turn.tenant, Some(&turn)).await {
        Ok(more) => more,
        Err(_) => {
            tracing::warn!("vocabulary worker tenant scan failed");
            false
        }
    };
    if turn.finish(&pool, more).await.is_err() {
        tracing::warn!("vocabulary worker turn was not returned; it expires");
    }
}

/// How many tenants one Server works for at once. A turn mostly waits for the
/// model and then uses one connection, so a quarter of the configured
/// connections keeps the rest for requests.
pub(super) fn places(db_max_conns: u32) -> usize {
    (db_max_conns / 4).max(1) as usize
}

/// Resume across restarts and replicas. No database transaction or connection
/// remains open while a model call is in progress.
pub(crate) async fn worker(weak: Weak<AppState>, pool: PgPool) {
    serve(weak, pool, LOOK).await;
}

pub(super) async fn serve(weak: Weak<AppState>, pool: PgPool, mut wait: Duration) {
    let mut running = JoinSet::new();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            Some(_) = running.join_next() => {}
        }
        let Some(state) = weak.upgrade() else { return };
        if state.draining.load(Ordering::Relaxed) {
            drop(state);
            while running.join_next().await.is_some() {}
            return;
        }
        let free = places(state.config.db_max_conns).saturating_sub(running.len());
        if free == 0 {
            wait = LOOK;
            continue;
        }
        wait = match take(&pool, free).await {
            Ok((turns, looked)) => {
                for turn in turns {
                    running.spawn(work(state.clone(), pool.clone(), turn));
                }
                // More tenants can be due than one statement looks at.
                if looked == 0 {
                    IDLE
                } else {
                    Duration::ZERO
                }
            }
            Err(_) => {
                tracing::warn!("vocabulary worker catalog read failed");
                LOOK
            }
        };
    }
}
