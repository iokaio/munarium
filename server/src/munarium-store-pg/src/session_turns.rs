// SPDX-License-Identifier: Apache-2.0
//! Recorded turns of research sessions.

use serde_json::Value;
use sqlx::PgPool;

/// The memory version of each fact layer behind one recorded turn, or behind
/// all turns of the session. None stands for a layer without a version.
pub async fn fact_versions(
    pool: &PgPool,
    tenant: &str,
    session: &str,
    ordinal: Option<i32>,
) -> sqlx::Result<Vec<Option<String>>> {
    sqlx::query_scalar(
        "SELECT DISTINCT layer->>'memory_version'
           FROM session_turns
          CROSS JOIN LATERAL jsonb_array_elements(hierarchy->'layers') AS layer
          WHERE tenant_id=$1 AND session_id=$2 AND ($3::int IS NULL OR ordinal=$3)
            AND layer->>'block'='fact_slice'",
    )
    .bind(tenant)
    .bind(session)
    .bind(ordinal)
    .fetch_all(pool)
    .await
}

/// The evidence layers of the first turn, as they were recorded.
pub async fn first_hierarchy(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    session: Option<&str>,
) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar(
        "SELECT hierarchy FROM session_turns
          WHERE tenant_id=$1 AND session_id=$2 AND ordinal=1",
    )
    .bind(tenant)
    .bind(session)
    .fetch_one(conn)
    .await
}
