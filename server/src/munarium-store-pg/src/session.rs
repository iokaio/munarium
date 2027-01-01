// SPDX-License-Identifier: Apache-2.0
//! How long PostgreSQL keeps the locks of a client that has vanished.
//!
//! A process or network can disappear without closing its connection. Behind
//! a proxy that stays up, PostgreSQL may never see that and keeps the
//! session, its transaction and every lock. These limits end such a session.
//! A shorter limit set by the operator always wins.

use sqlx::{postgres::PgPoolOptions, PgConnection};
use std::time::Duration;

/// For a transaction whose client sends nothing. Ordinary transactions only
/// work in memory between two statements. Those that wait for something
/// else call [`allow_idle`].
pub const IDLE_TRANSACTION: Duration = Duration::from_secs(60);

/// Pool options for every pool of the Server.
pub fn pool_options() -> PgPoolOptions {
    PgPoolOptions::new().after_connect(|conn, _| Box::pin(limit_connection(conn)))
}

/// Read the values in force first: the role, the database or the connection
/// string can set them. Keepalive finds a lost node within about 90 s, also
/// in a transaction without an idle limit. It cannot see past a proxy.
async fn limit_connection(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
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
