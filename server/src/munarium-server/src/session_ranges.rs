// SPDX-License-Identifier: Apache-2.0
//! Keeps the turns of sessions in ranges by time, with the next range ready.
use munarium_store_pg::{
    session_ranges::{prepare, remove_old_check, Ranges, Width},
    session_removal::{remove_old, Found},
};
use sqlx::{postgres::PgConnectOptions, PgPool};
use std::{sync::atomic::Ordering, time::Duration};

const GUIDE: &str = "server/docs/guides/server-1.7.md#session-turns-in-ranges";

/// For the start, before requests are taken. A failure must not stop Server: the
/// check can also have been removed since.
pub(crate) async fn before_serving(pool: &PgPool, direct: Option<&PgConnectOptions>) {
    match remove_old_check(pool, direct).await {
        Ok(Ranges::Ready) => {}
        Ok(Ranges::NotAllowed) => tracing::error!(
            guide = GUIDE,
            "an old check on session_turns will refuse new sessions, and the database role may not remove it"
        ),
        other => tracing::warn!(
            result = ?other,
            guide = GUIDE,
            "an old check on session_turns could not be removed yet; Server tries again"
        ),
    }
}

/// Looks again every ten minutes, and logs only what has changed.
/// `days` is the retention; None removes nothing.
pub(crate) async fn keep(
    pool: PgPool,
    direct: Option<PgConnectOptions>,
    width: Width,
    days: Option<u32>,
) {
    let mut before = None;
    let mut seen = Ok(Vec::new());
    loop {
        let found = prepare(&pool, direct.as_ref(), width)
            .await
            .map_err(|error| error.to_string());
        crate::metrics::SESSION_RANGES.store(found == Ok(Ranges::Ready), Ordering::Relaxed);
        let wait = match &found {
            Ok(Ranges::Elsewhere | Ranges::Postponed | Ranges::OlderServer) => 30,
            // This has read the whole table and seldom changes.
            Ok(Ranges::OtherIds) => 6 * 3600,
            _ => 600,
        };
        if before.as_ref() != Some(&found) {
            match &found {
                Ok(Ranges::Ready) => {
                    tracing::info!("session turns are in ranges and the next range is ready");
                }
                Ok(Ranges::Elsewhere) => {}
                Ok(Ranges::Postponed) => tracing::info!(
                    "a transaction was open on session_turns; its ranges are made later"
                ),
                Ok(Ranges::OlderServer) => tracing::info!(
                    "an older Server is running or stopped less than ten minutes ago; session turns are put in ranges when it is gone"
                ),
                Ok(Ranges::NotAllowed) => warn(
                    "the database role may not change the table session_turns; set MUNARIUM_DATABASE_DIRECT_URL with the role of its owner",
                ),
                Ok(Ranges::OtherIds) => {
                    warn("session_turns has a session ID that Server did not make");
                }
                Ok(Ranges::OtherOrder) => warn(
                    "the sort order of the database does not put session IDs in the order of time",
                ),
                Ok(Ranges::Additions(names)) => warn(&format!(
                    "session_turns has additions that would be lost: {names}"
                )),
                Err(error) => warn(error),
            }
            before = Some(found.clone());
        }
        if let (Ok(Ranges::Ready), Some(days)) = (&found, days) {
            let look = remove_old(&pool, direct.as_ref(), days as i32)
                .await
                .map_err(|error| error.to_string());
            if look != seen && look != Ok(vec![Found::Stopped(Ranges::Elsewhere)]) {
                report(&look);
                seen = look;
            }
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

fn report(look: &Result<Vec<Found>, String>) {
    for found in look.iter().flatten() {
        match found {
            Found::Removed { range } => {
                tracing::info!(range, "a range of session turns is removed")
            }
            Found::Waiting { range } => tracing::info!(
                range,
                "a range of session turns can go; it is removed if this stays so for a day"
            ),
            Found::Kept {
                range,
                session,
                why,
            } => tracing::info!(range, session, why, "a session keeps its range of turns"),
            Found::Stopped(reason) => {
                tracing::warn!(reason = ?reason, guide = GUIDE, "session turns are not removed now");
            }
        }
    }
    if let Err(error) = look {
        tracing::warn!(error, guide = GUIDE, "removal of old session turns failed");
    }
}

fn warn(reason: &str) {
    tracing::warn!(
        reason,
        guide = GUIDE,
        "session turns stay as they are; they cannot be put in ranges"
    );
}
