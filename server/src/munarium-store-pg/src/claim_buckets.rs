// SPDX-License-Identifier: Apache-2.0
//! Where the claims of a lineage are.
//!
//! Claims are divided by a bucket of their lineage root (migration 0176). Once
//! the table is divided, a new claim of a root goes to the part with its bucket,
//! and its ID names the bucket. Claims from before are in bucket 0. So a read
//! visits one part, or two for a root from before.
//!
//! The statements name the parts. PostgreSQL would also find them from the
//! bucket, but it can lock all parts first, and many requests would then meet in
//! its shared table of locks. A statement on `claims` itself sees every part and
//! is always right.
use crate::storage_err;
use munarium_core::Result;
use sqlx::PgPool;
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

/// The table, or after the division the parent of its parts.
const WHOLE: &str = "claims";
/// For a statement that names parts and also uses the table, as
/// `pg_get_constraintdef` does for a check, or that is followed by one in its
/// transaction. It locks the table before its parts, as every change of the table
/// does, and reads nothing. Put it in FROM before the parts.
pub(crate) const TABLE_FIRST: &str = "LEFT JOIN (SELECT FROM ONLY claims) AS whole ON false";
/// How often a handle that knows no parts looks for them.
const LOOK: Duration = Duration::from_secs(60);
/// Lineages whose place is remembered, at about 150 bytes for each. Another one
/// costs a lookup by key.
const REMEMBERED: usize = 65_536;

/// The ID of a new claim. Migration 0176 has the rule of a bucket, and without
/// one the ID has the old form.
pub(crate) fn new_id(bucket: Option<u16>) -> String {
    let random = uuid::Uuid::new_v4();
    let Some(bucket) = bucket else {
        return format!("claim-{}", random.simple());
    };
    let mut bytes = random.into_bytes();
    bytes[..2].copy_from_slice(&bucket.to_be_bytes());
    // The last 32 bits of the seconds.
    let seconds = chrono::Utc::now().timestamp() as u32;
    bytes[2..6].copy_from_slice(&seconds.to_be_bytes());
    let id = uuid::Builder::from_custom_bytes(bytes).into_uuid();
    format!("claim-{}", id.simple())
}

/// The bucket of a claim by its ID. The same as `claim_bucket` in migration
/// 0176. None for an ID that no claim can have.
fn bucket_of(id: &str) -> Option<u16> {
    let digits = id.strip_prefix("claim-").unwrap_or_default().as_bytes();
    let ours = digits.len() == 32
        && digits
            .iter()
            .all(|d| matches!(d, b'0'..=b'9' | b'a'..=b'f'))
        && digits[12] == b'8'
        && matches!(digits[16], b'8' | b'9' | b'a' | b'b');
    if !ours {
        return Some(0);
    }
    u16::from_str_radix(&id[6..10], 16).ok().filter(|b| *b > 0)
}

/// The tables with the claims of one lineage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    /// The bucket of new claims. None while the table is not divided, or if this
    /// Server does not know that yet.
    pub(crate) bucket: Option<u16>,
    /// The part of bucket 0 first. A change of the whole table locks its parts in
    /// this order, so neither waits for the other one.
    pub(crate) tables: Vec<String>,
}

impl Place {
    fn whole() -> Self {
        Self {
            bucket: None,
            tables: vec![WHOLE.to_owned()],
        }
    }

    /// What stands after FROM in a statement. It needs an alias.
    pub(crate) fn source(&self) -> String {
        match self.tables.as_slice() {
            [one] => one.clone(),
            several => {
                let parts: Vec<String> = several
                    .iter()
                    .map(|table| format!("SELECT * FROM {table}"))
                    .collect();
                format!("({})", parts.join(" UNION ALL "))
            }
        }
    }
}

/// Both never change for a version.
#[derive(Clone, Copy)]
struct Home {
    bucket: u16,
    in_bucket_0: bool,
}

/// What a process has learned about the parts. All handles of a store share it.
#[derive(Default)]
pub(crate) struct ClaimParts {
    /// The first bucket and the name of each part, in the order of the buckets.
    /// A divided table stays divided.
    parts: OnceLock<Vec<(u16, String)>>,
    looked: Mutex<Option<Instant>>,
    homes: Mutex<HashMap<(String, String), Home>>,
}

impl ClaimParts {
    /// Looks whether the table is divided, unless that is known.
    pub(crate) async fn learn(&self, pool: &PgPool) -> Result<()> {
        if self.parts.get().is_some() {
            return Ok(());
        }
        *self.looked.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        let found: Vec<(i32, String)> = sqlx::query_as(
            "SELECT substring(pg_get_expr(c.relpartbound, c.oid) FROM 'FROM \\((\\d+)\\)')::integer,
                    quote_ident(c.relname)
               FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
              WHERE i.inhparent = 'claims'::regclass ORDER BY 1",
        )
        .fetch_all(pool)
        .await
        .map_err(storage_err)?;
        if !found.is_empty() {
            let parts = found
                .into_iter()
                .filter_map(|(first, name)| Some((u16::try_from(first).ok()?, name)));
            let _ = self.parts.set(parts.collect());
        }
        Ok(())
    }

    fn part(parts: &[(u16, String)], bucket: u16) -> String {
        let after = parts.partition_point(|(first, _)| *first <= bucket);
        after
            .checked_sub(1)
            .map_or_else(|| WHOLE.to_owned(), |at| parts[at].1.clone())
    }

    /// The table that holds the claim with this ID, if there is one.
    pub(crate) fn table_of(&self, id: &str) -> String {
        match (self.parts.get(), bucket_of(id)) {
            (Some(parts), Some(bucket)) => Self::part(parts, bucket),
            _ => WHOLE.to_owned(),
        }
    }

    /// Where the claims of a version and its parents are. Ask before a
    /// transaction begins: this can take a connection from the pool.
    pub(crate) async fn of_version(
        &self,
        pool: &PgPool,
        tenant: &str,
        version: &str,
    ) -> Result<Place> {
        let due = self.parts.get().is_none() && {
            let looked = self.looked.lock().unwrap_or_else(PoisonError::into_inner);
            looked.is_none_or(|at| at.elapsed() >= LOOK)
        };
        if due {
            self.learn(pool).await?;
        }
        let Some(parts) = self.parts.get() else {
            return Ok(Place::whole());
        };
        let key = (tenant.to_owned(), version.to_owned());
        let known = {
            let homes = self.homes.lock().unwrap_or_else(PoisonError::into_inner);
            homes.get(&key).copied()
        };
        let home = match known {
            Some(home) => home,
            None => {
                let found: Option<(i32, bool)> = sqlx::query_as(
                    "SELECT lineage_bucket(h.lineage_root_id), h.in_bucket_0
                       FROM memory_versions v JOIN lineage_heads h
                         ON h.tenant_id = v.tenant_id AND h.lineage_root_id = v.lineage_root_id
                      WHERE v.tenant_id = $1 AND v.id = $2",
                )
                .bind(tenant)
                .bind(version)
                .fetch_optional(pool)
                .await
                .map_err(storage_err)?;
                // The caller finds out that the version is unknown.
                let Some((bucket, in_bucket_0)) = found else {
                    return Ok(Place::whole());
                };
                let home = Home {
                    bucket: bucket as u16,
                    in_bucket_0,
                };
                let mut homes = self.homes.lock().unwrap_or_else(PoisonError::into_inner);
                if homes.len() >= REMEMBERED {
                    homes.clear();
                }
                homes.insert(key, home);
                home
            }
        };
        let mut tables = vec![Self::part(parts, home.bucket)];
        if home.in_bucket_0 {
            tables.insert(0, Self::part(parts, 0));
        }
        Ok(Place {
            bucket: Some(home.bucket),
            tables,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::own_database::Database;

    /// The same rules in PostgreSQL. The values are fixed for ever.
    #[tokio::test]
    async fn the_bucket_of_a_root_and_of_an_id_never_changes() {
        assert_eq!(bucket_of(&new_id(None)), Some(0));
        for bucket in [1, 0x0a5f, u16::MAX] {
            assert_eq!(bucket_of(&new_id(Some(bucket))), Some(bucket));
        }
        let ids = [
            ("claim-3d7e65a1b2c38def9abcdef012345678", Some(0x3d7e)),
            ("claim-000065a1b2c38def9abcdef012345678", None),
            // Version 4, another variant, a capital letter, another length.
            ("claim-3d7e65a1b2c34def9abcdef012345678", Some(0)),
            ("claim-3d7e65a1b2c38defcabcdef012345678", Some(0)),
            ("claim-3D7e65a1b2c38def9abcdef012345678", Some(0)),
            ("claim-3d7e65a1b2c38def9abcdef01234567", Some(0)),
            ("ü", Some(0)),
        ];
        for (id, bucket) in ids {
            assert_eq!(bucket_of(id), bucket, "{id}");
        }
        let Some((database, store)) = Database::create().await else {
            return;
        };
        for id in ids
            .map(|(id, _)| id.to_owned())
            .into_iter()
            .chain([new_id(Some(7))])
        {
            let stored: i32 = sqlx::query_scalar("SELECT claim_bucket($1)")
                .bind(&id)
                .fetch_one(store.pool())
                .await
                .unwrap();
            assert_eq!(stored, bucket_of(&id).map_or(-1, i32::from), "{id}");
        }
        let roots: (i32, i32) = sqlx::query_as(
            "SELECT lineage_bucket('memv-0123456789abcdef0123456789abcdef'), lineage_bucket('root-6293')",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        // The second one begins with two bytes of 0.
        assert_eq!(roots, (15742, 1));
        database.drop(store).await;
    }
}
