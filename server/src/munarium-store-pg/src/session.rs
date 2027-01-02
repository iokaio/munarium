// SPDX-License-Identifier: Apache-2.0
//! How long PostgreSQL keeps the locks of a client that has vanished.
//!
//! A process or network can disappear without closing its connection. Behind
//! a proxy that stays up, PostgreSQL may never see that and keeps the
//! session, its transaction and every lock. These limits end such a session.
//! A shorter limit set by the operator always wins.

use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgConnection, PgPool,
};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

/// For a transaction whose client sends nothing. Ordinary transactions only
/// work in memory between two statements. Those that wait for something
/// else call [`allow_idle`].
pub const IDLE_TRANSACTION: Duration = Duration::from_secs(60);

/// The major version of PostgreSQL that Server is built and tested for.
const SUPPORTED_MAJOR: i32 = 16;

/// Log one warning if PostgreSQL has another major version. Server starts all
/// the same, because an installation may already run on one.
pub(crate) async fn check_version(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    let number: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
        .fetch_one(conn)
        .await?;
    if let Some(warning) = version_warning(number) {
        tracing::warn!("{warning}");
    }
    Ok(())
}

/// What to log for a `server_version_num` such as 160004, which is 16.4.
fn version_warning(number: i32) -> Option<String> {
    let major = number / 10_000;
    (major != SUPPORTED_MAJOR).then(|| {
        format!(
            "the database is PostgreSQL {major}, but Server is tested only with PostgreSQL \
             {SUPPORTED_MAJOR} and supports no other version. Server continues"
        )
    })
}

/// Pool options for a Server that connects to PostgreSQL itself.
pub fn pool_options() -> PgPoolOptions {
    PgPoolOptions::new().after_connect(|conn, _| Box::pin(limit_connection(conn)))
}

/// Options for another pool beside `pool`, to the same database and under the
/// same rules. Open it with the connect options of `pool`.
pub fn beside(pool: &PgPool, connections: u32) -> PgPoolOptions {
    pool.options().clone().max_connections(connections)
}

/// PostgreSQL goes on with a statement that its client gave up, also while it
/// waits for a lock. In this transaction PostgreSQL ends such a wait itself,
/// before the Server's own `limit`. A shorter limit of the operator stays.
pub async fn limit_lock_waits(tx: &mut PgConnection, limit: Duration) -> sqlx::Result<()> {
    sqlx::query(
        "SELECT set_config('lock_timeout', least(nullif(setting::bigint, 0), $1)::text, true)
           FROM pg_settings WHERE name = 'lock_timeout'",
    )
    .bind((limit - limit / 5).as_millis().max(1) as i64)
    .execute(tx)
    .await?;
    Ok(())
}

/// A pool whose address is a transaction pooler such as PgBouncer. Each
/// transaction can get another session of PostgreSQL, so nothing is set when a
/// connection opens. Poolers also refuse the parameter that sqlx sends for
/// floating-point text, which has had no effect since PostgreSQL 12.
pub(crate) async fn connect_pooler(
    url: &str,
    connections: u32,
) -> Result<Result<PgPool, String>, sqlx::Error> {
    let options = url.parse::<PgConnectOptions>()?.extra_float_digits(None);
    let pool = PgPoolOptions::new()
        .max_connections(connections)
        .connect_with(options)
        .await?;
    POOLED.store(true, Relaxed);
    Ok(match role_lacks(&pool).await? {
        None => Ok(pool),
        Some(reason) => Err(reason),
    })
}

/// Whether this process reaches its database through a pooler.
static POOLED: AtomicBool = AtomicBool::new(false);

/// Whether a statement with a bound partition key gets a name.
///
/// Such a statement has to be planned with its key each time. Without a
/// pooler it has no name for that reason. sqlx prepares it and executes it in
/// two steps, which a pooler can give to two sessions, and PgBouncer keeps
/// track of named statements only. There the role plans each execution anew.
pub fn named() -> bool {
    POOLED.load(Relaxed)
}

/// What Server sets for each connection if there is no pooler, or does
/// without names for. The sentence names what the role lacks.
async fn role_lacks(pool: &PgPool) -> Result<Option<String>, sqlx::Error> {
    let missing: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pg_settings
          WHERE (name = 'idle_in_transaction_session_timeout' AND setting = '0')
             OR (name = 'plan_cache_mode' AND setting <> 'force_custom_plan')
          ORDER BY name",
    )
    .fetch_all(pool)
    .await?;
    Ok((!missing.is_empty()).then(|| {
        format!(
            "the database role of Server needs other values for {} behind a connection pooler. \
             Run ALTER ROLE ... SET idle_in_transaction_session_timeout = '60s' and ALTER ROLE ... \
             SET plan_cache_mode = 'force_custom_plan', then reconnect the pooler. If there is no \
             pooler, write the same host, port and database in MUNARIUM_DATABASE_URL and \
             MUNARIUM_DATABASE_DIRECT_URL",
            missing.join(" and ")
        )
    }))
}

/// Read the values in force first: the role, the database or the connection
/// string can set them. Keepalive finds a lost node within about 90 s, also
/// in a transaction without an idle limit. It cannot see past a proxy.
pub(crate) async fn limit_connection(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT set_config(s.name, least(nullif(s.setting::bigint, 0), l.value)::text, false)
           FROM pg_settings s JOIN (VALUES
             ('idle_in_transaction_session_timeout', $1),
             ('tcp_keepalives_idle', 60), ('tcp_keepalives_interval', 10),
             ('tcp_keepalives_count', 3)) AS l(name, value) USING (name)
          WHERE s.name NOT LIKE 'tcp%'
             OR (inet_client_addr() IS NOT NULL AND version() LIKE '%linux%')",
    )
    .bind(IDLE_TRANSACTION.as_millis() as i64)
    .execute(conn)
    .await?;
    Ok(())
}

/// Let this transaction wait longer for work outside PostgreSQL. `None`
/// leaves only the operator's own limit.
pub async fn allow_idle(
    conn: &mut PgConnection,
    limit: Option<Duration>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT set_config(name, coalesce(least(nullif(reset_val::bigint, 0), $1), 0)::text, true)
           FROM pg_settings WHERE name = 'idle_in_transaction_session_timeout'",
    )
    .bind(limit.map(|limit| limit.as_millis() as i64))
    .execute(conn)
    .await?;
    Ok(())
}

/// Limit the silence of a session that holds a lock outside a transaction.
/// Returns the limit in force. Waiting for a lock or running a statement is
/// not silence.
pub async fn limit_idle_session(
    conn: &mut PgConnection,
    limit: Duration,
) -> Result<Duration, sqlx::Error> {
    // `set_config` answers with a unit, for example `30s`.
    let (millis, _): (i64, String) = sqlx::query_as(
        "SELECT millis, set_config('idle_session_timeout', millis::text, false)
           FROM (SELECT least(nullif(setting::bigint, 0), $1) AS millis
                   FROM pg_settings WHERE name = 'idle_session_timeout') AS own",
    )
    .bind(limit.as_millis() as i64)
    .fetch_one(conn)
    .await?;
    Ok(Duration::from_millis(millis as u64))
}

#[cfg(test)]
mod tests {
    use super::version_warning;

    #[test]
    fn only_another_major_version_gives_a_warning() {
        assert_eq!(version_warning(160_000), None);
        assert_eq!(version_warning(160_015), None);
        for (number, name) in [(150_012, "PostgreSQL 15,"), (170_002, "PostgreSQL 17,")] {
            let warning = version_warning(number).expect("a warning");
            assert!(warning.contains(name), "{warning}");
            assert!(warning.contains("only with PostgreSQL 16"), "{warning}");
        }
    }
}
