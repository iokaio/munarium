// SPDX-License-Identifier: Apache-2.0
//! ledger_events partition maintenance (2026-08-17). Migration 0002 ships
//! `ledger_events` range-partitioned on `tenant_seq` with one bounded
//! partition (p0: [0, 10M)) and a DEFAULT partition, and promised
//! maintenance "as an mmctl command" that never existed. The honest
//! mechanics changed the shape of the fix: because a DEFAULT partition
//! exists, overflow never fails an insert — but once rows land in the
//! default for a range, attaching a partition for that range fails with an overlap error and recovery is a manual
//! row-movement procedure (docs/ops/clustering.md). So maintenance must
//! run BEFORE overflow: this task creates the next 10M-wide partition when
//! the high-water mark comes within `HEADROOM` of the current top bound.
//!
//! Cluster-safe by construction: the DDL runs under
//! `pg_advisory_xact_lock(hashtext('munarium:partition-ddl'))` (the same
//! runtime-DDL idiom as collection partitions in munarium-retrieval-pg), so N
//! instances' concurrent sweeps serialize and the loser finds nothing to do.
//! The server spawns one sweep at startup and one per day, and repeats a
//! failed one after a few minutes.

use crate::storage_err;
use munarium_core::{KernelError, Result};
use sqlx::{PgConnection, PgPool, Row};

pub const PARTITION_WIDTH: i64 = 10_000_000;
/// Create the next partition when max(tenant_seq) is within this many rows
/// of the top bounded partition's upper bound.
pub const HEADROOM: i64 = 2_000_000;

/// One maintenance sweep. Returns the name of the partition it created, or
/// None when there was nothing to do.
pub async fn ensure_ledger_partitions(pool: &PgPool) -> Result<Option<String>> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('munarium:partition-ddl'))")
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;

    // Bounded partitions of ledger_events, by catalog: name + bound expr,
    // e.g. "FOR VALUES FROM ('0') TO ('10000000')"; the default partition
    // renders as "DEFAULT".
    let rows = sqlx::query(
        "SELECT c.relname AS name, pg_get_expr(c.relpartbound, c.oid) AS bound
           FROM pg_inherits i
           JOIN pg_class c ON c.oid = i.inhrelid
           JOIN pg_class p ON p.oid = i.inhparent
          WHERE p.relname = 'ledger_events'",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(storage_err)?;

    let mut top_upper: i64 = 0;
    for row in &rows {
        let bound: String = row.get("bound");
        if let Some(upper) = parse_upper_bound(&bound) {
            top_upper = top_upper.max(upper);
        }
    }
    if top_upper == 0 {
        return Err(KernelError::Storage(
            "ledger_events has no bounded partitions — migration 0002 did not apply?".into(),
        ));
    }

    let (max_seq,): (Option<i64>,) = sqlx::query_as("SELECT max(tenant_seq) FROM ledger_events")
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_err)?;
    let max_seq = max_seq.unwrap_or(0);
    if max_seq <= top_upper - HEADROOM {
        tx.commit().await.map_err(storage_err)?;
        return Ok(None);
    }

    let name = format!("ledger_events_p{}", top_upper / PARTITION_WIDTH);
    add_partition(&mut tx, &name, top_upper).await?;
    tx.commit().await.map_err(storage_err)?;
    Ok(Some(name))
}

/// Create the partition `name` for one width of rows from `lower`.
///
/// `CREATE TABLE ... PARTITION OF` locks the whole ledger exclusively: it
/// waits for every running read, and all later reads and writes wait for it.
/// Attaching a prepared table locks only the DEFAULT partition that way. Writes
/// and reads of one range never touch that partition. A read of all ranges
/// does, so the wait for the lock is short, and the caller tries again later.
async fn add_partition(conn: &mut PgConnection, name: &str, lower: i64) -> Result<()> {
    let upper = lower + PARTITION_WIDTH;
    for ddl in [
        "SET LOCAL lock_timeout = '250ms'".to_string(),
        // The parent alone numbers the rows, as with PARTITION OF.
        format!(
            "CREATE TABLE {name} (LIKE ledger_events INCLUDING ALL EXCLUDING IDENTITY
             EXCLUDING INDEXES EXCLUDING STATISTICS EXCLUDING COMMENTS)"
        ),
        format!(
            "ALTER TABLE ledger_events ATTACH PARTITION {name}
             FOR VALUES FROM ({lower}) TO ({upper})"
        ),
    ] {
        if let Err(e) = sqlx::query(&ddl).execute(&mut *conn).await {
            let code = e.as_database_error().and_then(|d| d.code());
            if code.as_deref() == Some("55P03") {
                return Err(KernelError::Storage(format!(
                    "creating {name} was postponed: a running read holds ledger_events_default"
                )));
            }
            // The overlap case: rows already sat in ledger_events_default for
            // this range (the sweep started too late, or a pre-sweep binary ran
            // long). This is the one manual procedure — say so loudly.
            return Err(KernelError::Storage(format!(
                "creating {name} failed ({e}); if this is a partition-overlap error, rows have \
                 already overflowed into ledger_events_default and need the manual row-movement \
                 procedure in docs/ops/clustering.md"
            )));
        }
    }
    Ok(())
}

fn parse_upper_bound(bound: &str) -> Option<i64> {
    // "FOR VALUES FROM ('0') TO ('10000000')" -> 10000000; "DEFAULT" -> None
    let to = bound.split(" TO (").nth(1)?;
    to.trim_end_matches(')')
        .trim()
        .trim_matches('\'')
        .parse()
        .ok()
}

/// Whether the role of `pool` may add partitions to these tables: whether it
/// owns them and may create tables in the schema of each.
pub async fn may_add_partitions(pool: &PgPool, tables: &[&str]) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT bool_and(pg_has_role(relowner, 'USAGE'))
                AND bool_and(has_schema_privilege(relnamespace, 'CREATE'))
           FROM pg_class WHERE oid = ANY($1::text[]::regclass[])",
    )
    .bind(tables)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// Whether the role of `pool` may create a collection: whether it may call the
/// function of migration 0183.
pub async fn may_create_collections(pool: &PgPool) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT has_function_privilege('create_collection_partition(text)', 'EXECUTE')",
    )
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

pub async fn prepare_audit(
    pool: &PgPool,
    at: chrono::DateTime<chrono::Utc>,
    ahead: bool,
) -> Result<chrono::DateTime<chrono::Utc>> {
    sqlx::query_scalar("SELECT prepare_interaction_ranges($1,$2)")
        .bind(at)
        .bind(ahead)
        .fetch_one(pool)
        .await
        .map_err(storage_err)
}

pub async fn expire_audit(pool: &PgPool, days: u32) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT retire_interaction_ranges(clock_timestamp() - $1 * interval '1 day')",
    )
    .bind(f64::from(days))
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

pub async fn cleanup_audit(pool: &PgPool) -> Result<bool> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    sqlx::query("SET LOCAL lock_timeout = '100ms'")
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    // Upgrading the recorded checksum of a draft installation leaves its
    // original boolean function in place. It already finished the entire
    // step. A new installation returns a name only for a cleared item.
    let step: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        "SELECT to_jsonb(child) FROM finish_interaction_retirement() AS step(child)",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?;
    let progress = match step {
        None => false,
        Some(None) => true,
        Some(Some(serde_json::Value::Bool(done))) => done,
        Some(Some(serde_json::Value::String(name))) => {
            drop_retired_child(&mut tx, &name).await?;
            true
        }
        _ => {
            return Err(KernelError::Storage(
                "invalid audit retirement result".into(),
            ))
        }
    };
    tx.commit().await.map_err(storage_err)?;
    Ok(progress)
}

async fn drop_retired_child(conn: &mut PgConnection, name: &str) -> Result<()> {
    // The function still holds the item lock. Resolve and quote both names
    // in PostgreSQL, in the same schema as the queue, before taking the
    // child lock. Refuse a reattachment even if it used a different parent.
    let child: String = sqlx::query_scalar(
        "SELECT format('%I.%I', n.nspname, r.relation_name)
         FROM interaction_retirements r
         JOIN pg_class c ON c.oid=r.tableoid
         JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE r.cleared AND r.relation_name=$1::name FOR UPDATE OF r",
    )
    .bind(name)
    .fetch_one(&mut *conn)
    .await
    .map_err(storage_err)?;
    sqlx::query(&format!("LOCK TABLE ONLY {child} IN ACCESS EXCLUSIVE MODE"))
        .execute(&mut *conn)
        .await
        .map_err(storage_err)?;
    let attached: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_inherits WHERE inhrelid=$1::regclass)")
            .bind(&child)
            .fetch_one(&mut *conn)
            .await
            .map_err(storage_err)?;
    if attached {
        return Err(KernelError::Storage(
            "refusing to drop a reattached audit child".into(),
        ));
    }
    sqlx::query(&format!("DROP TABLE {child}"))
        .execute(&mut *conn)
        .await
        .map_err(storage_err)?;
    sqlx::query_scalar::<_, bool>(
        "DELETE FROM interaction_retirements WHERE relation_name=$1::name AND cleared RETURNING true",
    )
    .bind(name)
    .fetch_one(conn)
    .await
    .map_err(storage_err)?;
    Ok(())
}

pub async fn overdue_audit(
    pool: &PgPool,
    days: u32,
) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
    sqlx::query_scalar("SELECT min(upper_at) FROM (
        SELECT upper_at FROM interaction_ranges WHERE upper_at<=clock_timestamp()-$1*interval '1 day'
        UNION ALL SELECT upper_at FROM interaction_retirements
    ) due").bind(f64::from(days)).fetch_one(pool).await.map_err(storage_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn audit_retirement_refuses_reattachment_and_rolls_back_a_failed_delete() {
        let Some((db, store)) = crate::own_database::Database::create().await else {
            return;
        };
        let pool = store.pool();
        assert!(!cleanup_audit(pool).await.unwrap());
        // Use an actual range with its original ownership and indexes.
        sqlx::raw_sql(
            "INSERT INTO interactions(tenant_id,id,uid,plane,method,created_at)
             VALUES ('red','one','writer','rest','GET',now()-interval '30 days');
             ALTER TABLE interactions DETACH PARTITION interactions_prior;
             WITH retired AS (DELETE FROM interaction_ranges WHERE relation_name='interactions_prior'
                              RETURNING relation_name,lower_at,upper_at)
             INSERT INTO interaction_retirements(relation_name,lower_at,upper_at)
                SELECT * FROM retired;",
        ).execute(pool).await.unwrap();
        // One page with a row, one empty page that marks the child clear.
        assert!(cleanup_audit(pool).await.unwrap());
        assert!(cleanup_audit(pool).await.unwrap());
        sqlx::raw_sql(
            "DO $$ DECLARE edge timestamptz; BEGIN
               SELECT upper_at INTO STRICT edge FROM interaction_retirements;
               EXECUTE format('ALTER TABLE interactions ATTACH PARTITION interactions_prior
                               FOR VALUES FROM (MINVALUE) TO (%L)',edge);
             END $$;",
        )
        .execute(pool)
        .await
        .unwrap();
        let error = cleanup_audit(pool).await.unwrap_err();
        assert!(error.to_string().contains("reattached audit child"));
        sqlx::raw_sql(
            "ALTER TABLE interactions DETACH PARTITION interactions_prior;
             CREATE FUNCTION stop_retirement() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               IF to_regclass('interactions_prior') IS NOT NULL THEN
                 RAISE EXCEPTION 'child still present';
               END IF;
               RAISE EXCEPTION 'stop after drop';
             END $$;
             CREATE TRIGGER stop_retirement BEFORE DELETE ON interaction_retirements
               FOR EACH ROW EXECUTE FUNCTION stop_retirement();",
        )
        .execute(pool)
        .await
        .unwrap();
        let error = cleanup_audit(pool).await.unwrap_err();
        assert!(error.to_string().contains("stop after drop"), "{error}");
        let saved: bool=sqlx::query_scalar(
           "SELECT cleared AND EXISTS (SELECT FROM interactions_prior WHERE tenant_id='red' AND id='one')
             FROM interaction_retirements WHERE relation_name='interactions_prior'"
        ).fetch_one(pool).await.unwrap();
        assert!(saved);
        sqlx::query("DROP TRIGGER stop_retirement ON interaction_retirements")
            .execute(pool)
            .await
            .unwrap();
        assert!(cleanup_audit(pool).await.unwrap());
        assert!(!cleanup_audit(pool).await.unwrap());
        let gone: bool = sqlx::query_scalar("SELECT to_regclass('interactions_prior') IS NULL")
            .fetch_one(pool)
            .await
            .unwrap();
        assert!(gone);
        db.drop(store).await;
    }

    #[test]
    fn bound_parsing_handles_catalog_forms() {
        assert_eq!(
            parse_upper_bound("FOR VALUES FROM ('0') TO ('10000000')"),
            Some(10_000_000)
        );
        assert_eq!(
            parse_upper_bound("FOR VALUES FROM (10000000) TO (20000000)"),
            Some(20_000_000)
        );
        assert_eq!(parse_upper_bound("DEFAULT"), None);
    }

    #[tokio::test]
    async fn a_running_read_postpones_the_partition_and_ledger_writes_continue() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
            return;
        };
        let store = crate::PgStore::connect(&url, "ledger-partitions")
            .await
            .unwrap();
        let pool = store.pool();
        // Far above every real row, and never committed.
        let (name, lower) = ("ledger_events_p_test", 1_000_000 * PARTITION_WIDTH);

        let mut read = pool.begin().await.unwrap();
        sqlx::query("SELECT max(tenant_seq) FROM ledger_events")
            .execute(&mut *read)
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let started = std::time::Instant::now();
        let refused = add_partition(&mut tx, name, lower).await.unwrap_err();
        assert!(refused.to_string().contains("postponed"), "{refused}");
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        tx.rollback().await.unwrap();
        read.rollback().await.unwrap();

        // Other tests read the ledger too, so an attempt may be postponed.
        for attempt in 1.. {
            let mut tx = pool.begin().await.unwrap();
            match add_partition(&mut tx, name, lower).await {
                Err(e) if e.to_string().contains("postponed") && attempt < 100 => continue,
                other => other.unwrap(),
            }
            // While the new partition is not committed, a write goes on.
            let mut writer = pool.begin().await.unwrap();
            sqlx::raw_sql(
                "SET LOCAL lock_timeout = '5s';
                 INSERT INTO ledger_events OVERRIDING SYSTEM VALUE
                 SELECT * FROM ledger_events WHERE tenant_seq = 1 AND tenant_id = ''",
            )
            .execute(&mut *writer)
            .await
            .unwrap();
            writer.rollback().await.unwrap();
            let (missing, identity): (i64, i64) = sqlx::query_as(
                "SELECT (SELECT count(*) FROM pg_index WHERE indrelid = 'ledger_events_p0'::regclass)
                      - (SELECT count(*) FROM pg_index WHERE indrelid = $1::regclass),
                        (SELECT count(*) FROM pg_attribute
                          WHERE attrelid = $1::regclass AND attidentity <> '')",
            )
            .bind(name)
            .persistent(crate::session::named())
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert_eq!((missing, identity), (0, 0));
            tx.rollback().await.unwrap();
            break;
        }
    }
}
