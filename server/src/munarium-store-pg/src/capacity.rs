// SPDX-License-Identifier: Apache-2.0
//! What the database permits this installation to use.

use sqlx::{postgres::PgConnectOptions, ConnectOptions, Connection};

/// Connections that PostgreSQL permits this role in this database together,
/// for all processes. Connections that it reserves for administrators are not
/// included. `url` must reach PostgreSQL itself, not a pooler.
pub async fn permitted_connections(url: &str) -> Result<u32, sqlx::Error> {
    let options = url.parse::<PgConnectOptions>()?.disable_statement_logging();
    let mut conn = sqlx::PgConnection::connect_with(&options).await?;
    let permitted: i32 = sqlx::query_scalar(
        "SELECT least(
                  current_setting('max_connections')::int
                    - current_setting('superuser_reserved_connections')::int
                    - coalesce(current_setting('reserved_connections', true)::int, 0),
                  nullif(r.rolconnlimit, -1), nullif(d.datconnlimit, -1))
           FROM pg_roles r, pg_database d
          WHERE r.rolname = current_user AND d.datname = current_database()",
    )
    .fetch_one(&mut conn)
    .await?;
    let _ = conn.close().await;
    Ok(u32::try_from(permitted).unwrap_or(0))
}
