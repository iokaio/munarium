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
/// work in memory between two statements. Those that wait for something else
/// call [`may_wait`].
pub const IDLE_TRANSACTION: Duration = Duration::from_secs(60);

/// For a transaction that stays open while one document goes to Server: three
/// requests of at most 30 s each.
pub(crate) const UPLOAD: Duration = Duration::from_secs(120);

/// Options for every pool on Matrix's own database. Pass
/// [`IDLE_TRANSACTION`]; tests use a shorter limit.
///
/// Every connection lands in `matrix` FIRST.
///
/// This is not a convenience. `sqlx::migrate!` creates its
/// `_sqlx_migrations` bookkeeping table in whatever the search path
/// resolves to, and `matrix_owner` is deliberately denied `public` — that
/// denial is a tested guarantee, not an oversight. Without this the service
/// cannot migrate against its own designed role posture.
///
/// `public` stays on the path so extension functions resolve; the role
/// still cannot write there, and the isolation scenario still proves it.
pub fn pool_options(idle: Duration) -> PgPoolOptions {
    PgPoolOptions::new().after_connect(move |conn, _| {
        Box::pin(async move {
            sqlx::query("SET search_path TO matrix, public")
                .execute(&mut *conn)
                .await?;
            limit_connection(conn, idle).await
        })
    })
}

/// Read the values in force first: the role, the database or the connection
/// string can set them. On Linux, keepalive finds a lost node within about
/// 90 s, also in a transaction without an idle limit. It cannot see past a proxy.
async fn limit_connection(conn: &mut PgConnection, idle: Duration) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT set_config(s.name, least(nullif(s.setting::bigint, 0), l.value)::text, false)
           FROM pg_settings s JOIN (VALUES
             ('idle_in_transaction_session_timeout', $1),
             ('tcp_keepalives_idle', 60), ('tcp_keepalives_interval', 10),
             ('tcp_keepalives_count', 3)) AS l(name, value) USING (name)
          WHERE s.name NOT LIKE 'tcp%'
             OR (inet_client_addr() IS NOT NULL AND version() LIKE '%linux%')",
    )
    .bind(idle.as_millis() as i64)
    .execute(conn)
    .await?;
    Ok(())
}

/// Let this transaction wait this long between two statements, or without an
/// end. The operator's own limit stays in force.
pub(crate) async fn may_wait(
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
