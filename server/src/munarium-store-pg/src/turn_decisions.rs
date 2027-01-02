// SPDX-License-Identifier: Apache-2.0
//! The decisions of a session turn that come before its collections, read in
//! one statement: the token, the session, its runbook and whether a retention
//! decision withholds a source of an earlier turn. The collections follow in a
//! second statement, because only the parsed runbook names them.
//!
//! Nothing here refuses. The caller evaluates the decisions in its own order.
use crate::storage_err;
use munarium_core::Result;
use sqlx::{PgPool, Row};

pub struct TurnDecisions {
    /// The token has a record and the record is withdrawn.
    pub token_withdrawn: bool,
    pub session: Option<SessionRecord>,
    /// Text and status of the newest version of the session's runbook. A
    /// removed version is here only when there is no other.
    pub runbook: Option<(String, String)>,
    /// An earlier turn used a source that is now withheld.
    pub session_denied: bool,
}

pub struct SessionRecord {
    pub uid: String,
    pub runbook_ref: String,
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub state: String,
}

/// `token` is the identifier to look up, `None` when this request needs no
/// look-up.
pub async fn read(
    pool: &PgPool,
    tenant: &str,
    token: Option<&str>,
    session: &str,
) -> Result<TurnDecisions> {
    let row = sqlx::query(
        "SELECT COALESCE((SELECT revoked_at IS NOT NULL FROM access_tokens
                           WHERE tenant_id = $1 AND jti = $2), false) AS token_withdrawn,
                s.id IS NOT NULL AS found,
                s.uid, s.runbook_ref, s.access_level, s.compartments, s.state,
                book.yaml, book.status,
                s.id IS NOT NULL AND EXISTS (
                    SELECT 1 FROM session_turns t
                      JOIN source_retention r ON r.tenant_id = t.tenant_id
                     WHERE t.tenant_id = $1 AND t.session_id = $3 AND r.denied
                       AND EXISTS (SELECT 1 FROM jsonb_array_elements(
                               CASE WHEN jsonb_typeof(t.hits) = 'array' THEN t.hits
                                    ELSE '[]'::jsonb END) h
                            WHERE h->>'source_id' = r.source_id)) AS session_denied
           FROM (VALUES (1)) AS one(row)
           LEFT JOIN sessions s ON s.tenant_id = $1 AND s.id = $3
           LEFT JOIN LATERAL (
                SELECT b.yaml, b.status FROM runbooks b
                 WHERE b.tenant_id = $1
                   AND (b.runbook_ref = s.runbook_ref
                        OR split_part(b.runbook_ref, '@', 1) = s.runbook_ref)
                 -- numeric version ordering: '@10' must beat '@9'
                 ORDER BY b.status = 'removed',
                          COALESCE(NULLIF(split_part(b.runbook_ref, '@', 2), '')::int, 0) DESC
                 LIMIT 1
           ) book ON true",
    )
    .bind(tenant)
    .bind(token)
    .bind(session)
    .fetch_one(pool)
    .await
    .map_err(storage_err)?;
    let found: bool = row.get("found");
    let yaml: Option<String> = row.get("yaml");
    Ok(TurnDecisions {
        token_withdrawn: row.get("token_withdrawn"),
        session: found.then(|| SessionRecord {
            uid: row.get("uid"),
            runbook_ref: row.get("runbook_ref"),
            access_level: row.get("access_level"),
            compartments: row.get("compartments"),
            state: row.get("state"),
        }),
        runbook: yaml.map(|yaml| (yaml, row.get("status"))),
        session_denied: row.get("session_denied"),
    })
}
