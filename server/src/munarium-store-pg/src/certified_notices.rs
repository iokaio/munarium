// SPDX-License-Identifier: Apache-2.0
//! Certified answers that Server withdrew because their evidence changed.

use sqlx::PgPool;

/// How many of them wait for a reviewer. These are the items of kind
/// `certification` that the review queue shows an operator as open.
pub async fn waiting(pool: &PgPool, tenant: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM certified_answers z
           LEFT JOIN LATERAL (
                SELECT a.record->>'action' AS action FROM review_actions a
                 WHERE a.tenant_id = $1 AND a.item = 'certification-' || z.id
                 ORDER BY a.head DESC LIMIT 1) last ON true
          WHERE z.tenant_id = $1 AND z.state = 'invalid' AND z.reviewed_at IS NOT NULL
            AND last.action IS DISTINCT FROM 'decide'
            AND NOT EXISTS (
                SELECT FROM unnest(z.collections) c(id)
                 WHERE NOT EXISTS (SELECT FROM collections k
                                    WHERE k.tenant_id = $1 AND k.id = c.id AND k.status = 'active'))",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
}
