// SPDX-License-Identifier: Apache-2.0
//! Divides the table of claims once, after the stored claims are checked.
use crate::metrics::CLAIM_PARTS;
use munarium_store_pg::claim_parts::{prepare, Parts};
use sqlx::{postgres::PgConnectOptions, PgPool};
use std::{
    num::NonZeroU16,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const GUIDE: &str = "server/docs/guides/server-1.7.md#claims-in-parts";
/// A claim with a reserved ID is found by a read of the whole table, and it
/// seldom goes away.
const AFTER_RESERVED: Duration = Duration::from_secs(6 * 3600);

pub(crate) struct Division {
    parts: NonZeroU16,
    before: Option<Result<Parts, String>>,
    not_before: Option<Instant>,
}

impl Division {
    pub(crate) fn into(parts: NonZeroU16) -> Self {
        Self {
            parts,
            before: None,
            not_before: None,
        }
    }

    /// Returns whether the next look should be soon. Logs only what has changed.
    pub(crate) async fn look(&mut self, pool: &PgPool, direct: Option<&PgConnectOptions>) -> bool {
        if self.not_before.is_some_and(|at| Instant::now() < at) {
            return false;
        }
        let found = prepare(pool, direct, self.parts.get())
            .await
            .map_err(|error| error.to_string());
        if let Ok(Parts::Ready(parts)) = found {
            CLAIM_PARTS.store(parts as u64, Ordering::Relaxed);
        }
        self.not_before =
            matches!(found, Ok(Parts::ReservedId(_))).then(|| Instant::now() + AFTER_RESERVED);
        let soon = matches!(
            found,
            Ok(Parts::Elsewhere | Parts::Postponed | Parts::OlderServer | Parts::Unchecked)
        );
        if self.before.as_ref() != Some(&found) {
            self.report(&found);
            self.before = Some(found);
        }
        soon
    }

    fn report(&self, found: &Result<Parts, String>) {
        match found {
            Ok(Parts::Ready(parts)) => {
                tracing::info!(parts, "the table claims is in parts");
                // One more for the claims from before.
                if *parts != usize::from(self.parts.get()) + 1 {
                    tracing::warn!(
                        parts = parts - 1,
                        setting = self.parts,
                        guide = GUIDE,
                        "MUNARIUM_CLAIM_PARTS has no effect; the table claims was divided with another number"
                    );
                }
            }
            Ok(Parts::Elsewhere | Parts::Unchecked) => {}
            Ok(Parts::Postponed) => tracing::info!(
                "the table claims was in use or has just been changed; it is divided later"
            ),
            Ok(Parts::OlderServer) => tracing::info!(
                "an older Server is running or stopped less than ten minutes ago; the table claims is divided when it is gone"
            ),
            Ok(Parts::NotAllowed) => warn(
                "the database role may not change the table claims; set MUNARIUM_DATABASE_DIRECT_URL with the role of its owner",
            ),
            Ok(Parts::ReservedId(id)) => warn(&format!(
                "the ID of claim {id} has the form that is reserved for claims in the new parts"
            )),
            Ok(Parts::Additions(names)) => {
                warn(&format!("claims has additions that would be lost: {names}"))
            }
            Err(error) => warn(error),
        }
    }
}

fn warn(reason: &str) {
    tracing::warn!(
        reason,
        guide = GUIDE,
        "the table claims stays as it is; it cannot be divided"
    );
}
