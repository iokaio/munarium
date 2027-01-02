// SPDX-License-Identifier: Apache-2.0
//! Metadata only, including when called against the 1.6 schema.
use crate::migrate::Unprepared;
use sqlx::PgConnection;

pub(crate) async fn unprepared(conn: &mut PgConnection) -> sqlx::Result<Option<Unprepared>> {
    // Both scans read the three key fields from the heap. Neither needs
    // out-of-line request or response values, nor the existing indexes.
    let bytes: Option<i64> = sqlx::query_scalar(
        r"SELECT pg_relation_size(t.oid) FROM pg_class t
           WHERE t.oid=to_regclass('interactions') AND t.relkind='r'
             AND NOT (
               EXISTS (SELECT FROM pg_index i
                 JOIN pg_class k ON k.oid=i.indexrelid
                 JOIN pg_am m ON m.oid=k.relam
                WHERE i.indrelid=t.oid AND i.indexrelid=to_regclass('interactions_range_key')
                  AND i.indisunique AND i.indisvalid AND i.indisready AND i.indimmediate
                  AND i.indpred IS NULL AND i.indnatts=3 AND i.indnkeyatts=3
                  AND m.amname='btree' AND i.indoption::text='0 0 0'
                  AND NOT EXISTS (
                      SELECT FROM generate_series(0,2) AS pos(n)
                      JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=i.indkey[n]
                      JOIN pg_opclass op ON op.oid=i.indclass[n]
                      WHERE a.attcollation<>i.indcollation[n] OR NOT op.opcdefault)
                  AND pg_get_indexdef(k.oid,1,false)='tenant_id'
                  AND pg_get_indexdef(k.oid,2,false)='id'
                  AND pg_get_indexdef(k.oid,3,false)='created_at'
                  AND NOT EXISTS (SELECT FROM pg_constraint WHERE conindid=k.oid))
               AND EXISTS (SELECT FROM pg_constraint c
                 CROSS JOIN LATERAL (SELECT substring(pg_get_expr(c.conbin,c.conrelid)
                   FROM $re$^\(created_at < '([^']+)'::timestamp with time zone\)$$re$)::timestamptz AS edge) x
                 WHERE c.conrelid=t.oid AND c.conname='prior_end' AND c.contype='c'
                   AND NOT c.connoinherit AND c.convalidated
                   AND isfinite(x.edge) AND x.edge>clock_timestamp())
             )"
    ).fetch_optional(conn).await?;
    Ok(bytes.map(|bytes| Unprepared {
        version: 142,
        table: "interactions",
        bytes,
        preparation: "Build interactions_range_key concurrently and validate prior_end with a future cutoff as described in server/docs/ops/clustering.md.",
    }))
}
