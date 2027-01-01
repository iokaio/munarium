// SPDX-License-Identifier: Apache-2.0
//! The values of a claim that this Server can read, and a constraint that
//! admits exactly these.
//!
//! A full read of a lineage fails if any of its claims has a value that this
//! Server does not know. A read of a part does not see the other claims, so it
//! could answer where the full read fails. It is used only while the database
//! has checked every stored claim with this constraint.
//!
//! The constraint is not in a migration, because the check of a large table
//! would hold up the start of Server. [`prepare`] makes it beside the running
//! Servers, or the owner of the table makes it with the statements of the
//! upgrade guide.
//!
//! The build with `serde_json/arbitrary_precision` also reads larger numbers.
//! The constraint refuses them there too, because other builds cannot read them.
//!
//! # A new value
//!
//! The definition takes its values from the lists below, so a change of a list
//! changes it. Stored claims then count as unchecked, and a test fails. A change
//! that lets Server read another value must also, in a migration:
//! drop this constraint and add the one of the next version
//! (`claims_readable_2`), `NOT VALID`, with the new value. Server must not
//! write such a value before that. During a rolling upgrade an older Server
//! then finds no constraint of its own version. It reads in full again, fails
//! on the new value as before, and does not add its constraint back.
use crate::storage_err;
use munarium_core::{types::*, KernelError, Result};
use sqlx::{postgres::PgConnectOptions, ConnectOptions, Connection, PgConnection, PgPool};
use std::sync::LazyLock;

pub(crate) const CLAIM_TYPES: [(&str, ClaimType); 3] = [
    ("fact", ClaimType::Fact),
    ("update", ClaimType::Update),
    ("correction", ClaimType::Correction),
];
pub(crate) const STATUSES: [(&str, ClaimStatus); 2] = [
    ("accepted", ClaimStatus::Accepted),
    ("disputed", ClaimStatus::Disputed),
];
pub(crate) const PROVENANCES: [(&str, Provenance); 5] = [
    ("witnessed", Provenance::Witnessed),
    ("backfilled", Provenance::Backfilled),
    ("repaired", Provenance::Repaired),
    ("emergent", Provenance::Emergent),
    ("coverage_repair", Provenance::CoverageRepair),
];

/// A value outside the list fails the read. It comes from a newer writer or a
/// corrupt row, and to read it as the first member of its enum would quietly
/// promote a disputed or corrected claim.
pub(crate) fn known<T: Copy>(values: &[(&str, T)], column: &str, text: &str) -> Result<T> {
    let found = values.iter().find(|(name, _)| *name == text);
    found
        .map(|(_, value)| *value)
        .ok_or_else(|| KernelError::Storage(format!("unknown {column} '{text}' in the database")))
}

/// The constraint in the words of `pg_get_constraintdef`, with which a read
/// compares it. An origin is an object that `ClaimOrigin` accepts. Origin and
/// evidence have at most 127 levels and no number that the decoder of JSON takes
/// for infinite.
pub(crate) static DEFINITION: LazyLock<String> = LazyLock::new(|| {
    let decodes = |column: &str| {
        // `serde_json` multiplies the first 20 digits by 1e289. From here on the
        // product is infinite, also for `f64::MAX`.
        let limit = format!("17976931348623156225{}", "0".repeat(289));
        format!(
            "(NOT ({column} @? 'strict $.**{{127 to last}}?(@.type() == \"array\" \
             || @.type() == \"object\")'::jsonpath)) \
             AND (NOT ({column} @? 'strict $.**?(@ >= {limit} || @ <= -{limit})'::jsonpath))"
        )
    };
    let required =
        |field: &str| format!("(jsonb_typeof((origin -> '{field}'::text)) = 'string'::text)");
    let optional = |field: &str| {
        format!(
            "(COALESCE(jsonb_typeof((origin -> '{field}'::text)), 'null'::text) \
             = ANY (ARRAY['string'::text, 'null'::text]))"
        )
    };
    let origin = [
        "(jsonb_typeof(origin) = 'object'::text)".to_string(),
        required("kind"),
        required("source_id"),
        required("mapping_version"),
        required("row_key"),
        optional("event_position"),
        optional("observed_at"),
        optional("evidence_id"),
        decodes("origin"),
    ]
    .join(" AND ");
    let one_of = |column: &str, names: Vec<&str>| {
        let names: Vec<String> = names.iter().map(|n| format!("'{n}'::text")).collect();
        format!("({column} = ANY (ARRAY[{}]))", names.join(", "))
    };
    format!(
        "CHECK ((((seq >= 0) AND {} AND {} AND {} AND ((origin IS NULL) OR ({origin})) \
         AND ((evidence IS NULL) OR ({}))) IS TRUE))",
        one_of("claim_type", CLAIM_TYPES.iter().map(|v| v.0).collect()),
        one_of("status", STATUSES.iter().map(|v| v.0).collect()),
        one_of("provenance", PROVENANCES.iter().map(|v| v.0).collect()),
        decodes("evidence"),
    )
});

/// What [`prepare`] found or did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// Every stored claim can be read.
    Done,
    /// Another Server is checking them now.
    Elsewhere,
    /// A Server that reads other values has its own constraint.
    Replaced,
    /// The database role may not change the table.
    NotAllowed,
}

/// Adds the constraint and checks the stored claims with it, unless that is
/// done. Safe at any time and from several Servers. Reads and writes go on
/// meanwhile, except for a moment when it adds the constraint. It gives that up
/// after a second, so that a long transaction does not hold up those behind it.
///
/// `direct` is the address of PostgreSQL itself if `pool` goes through a
/// pooler, which could give the lock and the settings of this work to others.
///
/// It fails while a stored claim exists that this Server cannot read.
pub async fn prepare(pool: &PgPool, direct: Option<&PgConnectOptions>) -> Result<Check> {
    let mut pooled = pool.acquire().await.map_err(storage_err)?;
    if let Ok(check) = look(&mut pooled).await.map_err(storage_err)? {
        return Ok(check);
    }
    drop(pooled);
    // An own connection: the check can take long and must not use the pool.
    let own = pool.connect_options();
    let mut conn = direct
        .unwrap_or(&own)
        .connect()
        .await
        .map_err(storage_err)?;
    let result = prepare_on(&mut conn).await;
    // Its lock and its settings end with the session.
    conn.close().await.map_err(storage_err)?;
    match result {
        Err(e) if e.as_database_error().and_then(|e| e.code()).as_deref() == Some("42501") => {
            Ok(Check::NotAllowed)
        }
        result => result.map_err(storage_err),
    }
}

/// The result, or whether the constraint is there but not validated.
async fn look(conn: &mut PgConnection) -> sqlx::Result<std::result::Result<Check, bool>> {
    let found: Vec<(String, bool, String)> = sqlx::query_as(
        "SELECT conname::text, convalidated, replace(pg_get_constraintdef(oid), ' NOT VALID', '')
           FROM pg_constraint
          WHERE conrelid = 'claims'::regclass AND starts_with(conname::text, 'claims_readable_')",
    )
    .fetch_all(conn)
    .await?;
    if found.iter().any(|(name, ..)| name != "claims_readable_1") {
        return Ok(Ok(Check::Replaced));
    }
    match found.first() {
        None => Ok(Err(false)),
        Some((_, _, definition)) if *definition != *DEFINITION => Err(sqlx::Error::Protocol(
            "the constraint claims_readable_1 has another definition".into(),
        )),
        Some((_, true, _)) => Ok(Ok(Check::Done)),
        Some((_, false, _)) => Ok(Err(true)),
    }
}

async fn prepare_on(conn: &mut PgConnection) -> sqlx::Result<Check> {
    let mine: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_lock(hashtextextended('munarium:claim-values', 0))",
    )
    .fetch_one(&mut *conn)
    .await?;
    if !mine {
        return Ok(Check::Elsewhere);
    }
    sqlx::query(
        "SELECT set_config('statement_timeout', '0', false), set_config('lock_timeout', '1s', false)",
    )
    .execute(&mut *conn)
    .await?;
    let mut tx = conn.begin().await?;
    // A migration of a newer Server waits behind this lock or comes before it.
    sqlx::query("LOCK TABLE claims IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    match look(&mut tx).await? {
        Ok(check) => return Ok(check),
        Err(true) => {}
        Err(false) => {
            let add = format!(
                "ALTER TABLE claims ADD CONSTRAINT claims_readable_1 {} NOT VALID",
                *DEFINITION
            );
            sqlx::query(&add).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    sqlx::query("ALTER TABLE claims VALIDATE CONSTRAINT claims_readable_1")
        .execute(&mut *conn)
        .await?;
    look(conn)
        .await
        .map(|found| found.unwrap_or(Check::Elsewhere))
}
