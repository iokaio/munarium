// SPDX-License-Identifier: Apache-2.0
//! Index files that nothing uses any more.
//!
//! [`retire`] takes the bindings of a version that is not needed and gives up
//! its artifacts that nothing else uses. [`release`] then dates them. Every
//! transaction that gives an artifact a name locks the row of its version
//! first ([`lock_version`]), then artifacts, then bindings. So whoever comes
//! second sees what the first one did.
use munarium_core::{KernelError, Result};
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};
use std::time::Duration;

use crate::storage_err;

/// Keeps `version` from being retired until `tx` ends. A version that is not
/// there has nothing to lock.
pub async fn lock_version(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    version: &str,
) -> Result<()> {
    sqlx::query("SELECT FROM index_versions WHERE tenant_id = $1 AND id = $2 FOR SHARE")
        .bind(tenant)
        .bind(version)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
    Ok(())
}

/// Whether a serving binding names a verified artifact of `version`. It stays
/// so while `tx` holds a lock on the version.
pub async fn is_bound(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    version: &str,
) -> Result<bool> {
    sqlx::query_scalar(&format!("SELECT {BOUND}"))
        .bind(tenant)
        .bind(version)
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)
}

const BOUND: &str = "EXISTS (
    SELECT FROM index_artifact_bindings b
      JOIN index_artifacts a USING (tenant_id, index_version_id, artifact_id)
     WHERE b.tenant_id = $1 AND b.index_version_id = $2
       AND b.slot = 'serving' AND a.state = 'verified')";

/// Whether [`retire`] gave up a version. Its own artifact can still be there
/// as a part of a newer one, so the event counts as well as the state.
const GIVEN_UP: &str = "(EXISTS (
    SELECT FROM index_artifacts
     WHERE tenant_id = $1 AND index_version_id = $2 AND state = 'retired')
 OR EXISTS (
    SELECT FROM index_artifact_binding_events
     WHERE tenant_id = $1 AND index_version_id = $2 AND operation = 'retire'))";

/// What to do about a version that [`passages_in_postgres`] is false for.
pub const BUILD_A_NEW_VERSION: &str = "its passages are not in PostgreSQL, so its artifact \
    cannot be built again; build a new version from the originals and activate that one";

/// Whether PostgreSQL has the passages of `version`, so that its artifact can
/// be built from there again. A version can keep them only in the parts of its
/// index, and `retireOld` removes the passages of old versions.
pub async fn passages_in_postgres(
    conn: &mut PgConnection,
    tenant: &str,
    version: &str,
) -> Result<bool> {
    match Version::read(conn, tenant, version, "").await? {
        Some(read) => read.has_passages(conn).await,
        None => Ok(false),
    }
}

/// What a refusal says to do about the artifact of `version`: `rebuild` if
/// that can be done, else [`BUILD_A_NEW_VERSION`].
pub async fn advice(
    conn: &mut PgConnection,
    tenant: &str,
    version: &str,
    rebuild: &'static str,
) -> Result<&'static str> {
    Ok(match passages_in_postgres(conn, tenant, version).await? {
        true => rebuild,
        false => BUILD_A_NEW_VERSION,
    })
}

/// The same for a version that no serving artifact answers for. A build in
/// parts stages one, which can be promoted while it is there.
pub async fn how_to_bind(
    conn: &mut PgConnection,
    tenant: &str,
    version: &str,
    rebuild: &'static str,
) -> Result<&'static str> {
    let staged: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM index_artifact_bindings
              WHERE tenant_id = $1 AND index_version_id = $2 AND slot = 'staged')",
    )
    .bind(tenant)
    .bind(version)
    .fetch_one(&mut *conn)
    .await
    .map_err(storage_err)?;
    match advice(conn, tenant, version, rebuild).await? {
        BUILD_A_NEW_VERSION if staged => Ok("promote its staged artifact"),
        said => Ok(said),
    }
}

/// Refuses to activate a version whose files were given up, if searches of
/// the scope read files. The caller changes the version in `tx` afterwards.
pub async fn refuse_retired(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    scope_kind: &str,
    scope_id: &str,
    version: &str,
) -> Result<()> {
    sqlx::query("SELECT FROM index_versions WHERE tenant_id = $1 AND id = $2 FOR NO KEY UPDATE")
        .bind(tenant)
        .bind(version)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
    let refused: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (
             SELECT FROM retrieval_rollout
              WHERE tenant_id = $1 AND scope_kind = $3 AND scope_id = $4 AND serving = 'datastore')
            AND {GIVEN_UP} AND NOT {BOUND}"
    ))
    .bind(tenant)
    .bind(version)
    .bind(scope_kind)
    .bind(scope_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage_err)?;
    if refused {
        let rebuild = "build its artifact again and promote it before activating";
        let advice = advice(tx, tenant, version, rebuild).await?;
        return Err(KernelError::InvalidInput(format!(
            "the index files of version {version} are no longer kept, and {scope_kind} {scope_id} \
             is searched from index files; {advice}"
        )));
    }
    Ok(())
}

/// Versions that have artifacts, of all tenants, in the order of their keys.
pub async fn versions_after(
    pool: &PgPool,
    after: (&str, &str),
    limit: i64,
) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT DISTINCT tenant_id, index_version_id FROM index_artifacts
          WHERE state <> 'retired' AND (tenant_id, index_version_id) > ($1, $2)
          ORDER BY tenant_id, index_version_id LIMIT $3",
    )
    .bind(after.0)
    .bind(after.1)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Gives up what nothing uses of one version and returns the number of
/// artifacts. `keep` is the retention: whatever was in use within it stays.
/// A version that another transaction holds waits for the next pass.
pub async fn retire(pool: &PgPool, tenant: &str, version: &str, keep: Duration) -> Result<u64> {
    let keep = keep.as_secs_f64();
    // Most versions have nothing to give up. They are not locked.
    let mut conn = pool.acquire().await.map_err(storage_err)?;
    let Some(unlocked) = Version::read(&mut conn, tenant, version, "").await? else {
        return Ok(0);
    };
    if unlocked.building(&mut conn, keep).await?
        || (unlocked.unused(&mut conn, keep).await?.is_empty()
            && (!unlocked.has_bindings(&mut conn).await?
                || unlocked.needed(&mut conn, keep).await?))
    {
        return Ok(0);
    }
    drop(conn);

    let mut tx = pool.begin().await.map_err(storage_err)?;
    let Some(locked) =
        Version::read(&mut tx, tenant, version, " FOR UPDATE OF v SKIP LOCKED").await?
    else {
        return Ok(0);
    };
    sqlx::query(
        "SELECT FROM index_artifacts
          WHERE tenant_id = $1 AND index_version_id = $2 AND state <> 'retired'
          ORDER BY artifact_id FOR UPDATE",
    )
    .bind(tenant)
    .bind(version)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    // Each statement from here on sees what was committed before the locks.
    if locked.building(&mut tx, keep).await? {
        return Ok(0);
    }
    // Said with what is given up, because these files can be the only copy.
    let has_passages = locked.has_passages(&mut tx).await?;
    let reason = match has_passages {
        true => "nothing uses this version any more",
        false => "nothing uses this version any more; its passages are not in PostgreSQL",
    };
    let mut unbound = 0;
    if !locked.needed(&mut tx, keep).await? {
        unbound = sqlx::query(
            "WITH taken AS (
                 DELETE FROM index_artifact_bindings
                  WHERE tenant_id = $1 AND index_version_id = $2
              RETURNING slot, artifact_id, generation)
             INSERT INTO index_artifact_binding_events
                 (tenant_id, event_id, index_version_id, slot, from_artifact_id,
                  from_generation, operation, actor, reason)
             SELECT $1, gen_random_uuid()::text, $2, slot, artifact_id, generation,
                    'retire', 'server', $3
               FROM taken",
        )
        .bind(tenant)
        .bind(version)
        .bind(reason)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?
        .rows_affected();
    }
    let unused = locked.unused(&mut tx, keep).await?;
    let retired = sqlx::query(
        "WITH given_up AS (
             UPDATE index_artifacts SET state = 'retired', retired_at = now()
              WHERE tenant_id = $1 AND index_version_id = $2 AND artifact_id = ANY($3)
          RETURNING artifact_id, artifact_uri, bytes_len)
         INSERT INTO index_artifact_removals
             (tenant_id, index_version_id, artifact_id, artifact_uri, bytes_len)
         SELECT $1, $2, artifact_id, artifact_uri, bytes_len FROM given_up",
    )
    .bind(tenant)
    .bind(version)
    .bind(&unused)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?
    .rows_affected();
    let lost = !has_passages && unbound + retired > 0 && !locked.has_bindings(&mut tx).await?;
    tx.commit().await.map_err(storage_err)?;
    if lost {
        tracing::warn!(
            tenant,
            version,
            scope = locked.scope(),
            artifacts = retired,
            "an index version is given up and PostgreSQL does not have its passages, so its \
             artifact cannot be built again"
        );
    }
    Ok(retired)
}

/// Dates up to `limit` artifacts that an earlier transaction has given up.
pub async fn release(pool: &PgPool, limit: i64) -> Result<u64> {
    sqlx::query(
        "UPDATE index_artifact_removals SET released_at = now()
          WHERE ctid = ANY (ARRAY (
              SELECT ctid FROM index_artifact_removals
               WHERE released_at IS NULL
               ORDER BY added_at LIMIT $1 FOR UPDATE SKIP LOCKED))",
    )
    .bind(limit)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
    .map_err(storage_err)
}

/// A version and the collection, or the shape without one, that it belongs to.
struct Version<'a> {
    tenant: &'a str,
    id: &'a str,
    collection: Option<String>,
    shape: String,
    /// It recorded its documents. An older one has only their passages.
    recorded: bool,
}

/// Documents of a version that a rule asks for.
enum Documents {
    /// Document and the digest of its content.
    Known(Vec<(String, String)>),
    /// The version has no record and its passages are gone.
    Unknown,
}

const HELD: &str = "r.hold";
const ERASED: &str = "r.denied AND r.cleanup_state <> 'retained'";

impl<'a> Version<'a> {
    async fn read(
        conn: &mut PgConnection,
        tenant: &'a str,
        id: &'a str,
        lock: &str,
    ) -> Result<Option<Self>> {
        let row = sqlx::query(&format!(
            "SELECT v.collection_id, v.shape_ref, v.filter_sources_sha256 IS NOT NULL AS recorded
               FROM index_versions v WHERE v.tenant_id = $1 AND v.id = $2{lock}"
        ))
        .bind(tenant)
        .bind(id)
        .fetch_optional(conn)
        .await
        .map_err(storage_err)?;
        Ok(row.map(|row| Self {
            tenant,
            id,
            collection: row.get("collection_id"),
            shape: row.get("shape_ref"),
            recorded: row.get("recorded"),
        }))
    }

    fn kind(&self) -> &'static str {
        match self.collection {
            Some(_) => "collection",
            None => "shape",
        }
    }

    fn scope(&self) -> &str {
        self.collection.as_deref().unwrap_or(&self.shape)
    }

    /// The versions `o` of the same scope, whose ID is $3.
    fn same_scope(&self) -> &'static str {
        match self.collection {
            Some(_) => "o.collection_id = $3",
            None => "o.collection_id IS NULL AND o.shape_ref = $3",
        }
    }

    /// A build keeps parts of the version that is active when it begins, and
    /// names them at its end. All that is given up was out of use for
    /// `keep`, so only a build that runs for longer can name it. A build of
    /// this version itself always counts.
    async fn building(&self, conn: &mut PgConnection, keep: f64) -> Result<bool> {
        sqlx::query_scalar(&format!(
            "SELECT EXISTS (
                 SELECT FROM index_build_attempts a
                   LEFT JOIN index_versions o ON o.tenant_id = a.tenant_id AND o.id = a.index_version_id
                  WHERE a.tenant_id = $1 AND a.state IN ('running', 'sealed')
                    AND (a.index_version_id = $2
                      OR (a.created_at < now() - make_interval(secs => $5)
                        AND (o.id IS NULL OR ({same})))))
                OR EXISTS (
                 SELECT FROM index_build_jobs j
                   LEFT JOIN index_versions o ON o.tenant_id = j.tenant_id AND o.id = j.index_version_id
                  WHERE j.tenant_id = $1 AND j.state IN ('pending', 'running')
                    AND (j.index_version_id = $2
                      OR (j.claimed_at < now() - make_interval(secs => $5)
                        AND ((j.scope_kind = $4 AND j.scope_id = $3) OR ({same})))))",
            same = self.same_scope()
        ))
        .bind(self.tenant)
        .bind(self.id)
        .bind(self.scope())
        .bind(self.kind())
        .bind(keep)
        .fetch_one(conn)
        .await
        .map_err(storage_err)
    }

    /// Whether the bindings of this version stay.
    async fn needed(&self, conn: &mut PgConnection, keep: f64) -> Result<bool> {
        // The age counts from the same moment as the horizon in `warmer.rs`,
        // which is never longer than `keep`. So a version that the search
        // Servers must still hold is never given up. Change both together.
        let (named, previous): (bool, bool) = sqlx::query_as(&format!(
            "SELECT v.active
                 OR coalesce(v.deactivated_at, v.built_at) > now() - make_interval(secs => $4)
                 OR EXISTS (
                     SELECT FROM index_artifact_binding_events e
                      WHERE e.tenant_id = $1 AND e.index_version_id = $2 AND e.operation <> 'retire'
                        AND e.occurred_at > now() - make_interval(secs => $4))
                 OR EXISTS (
                     SELECT FROM index_artifact_bindings b
                      WHERE b.tenant_id = $1 AND b.index_version_id = $2 AND b.slot = 'shadow')
                 OR EXISTS (
                     SELECT FROM collection_inference_bindings i
                      WHERE i.tenant_id = $1 AND i.collection_id = v.collection_id
                        AND $2 IN (i.semantic_index_id, i.prior_index_id))
                 OR EXISTS (
                     SELECT FROM index_version_waits w
                      WHERE w.tenant_id = $1 AND w.index_version_id = $2
                        AND w.ended_because IS NULL),
                 coalesce(v.id = (
                     SELECT o.id FROM index_versions o
                      WHERE o.tenant_id = $1 AND {same} AND NOT o.active AND o.activated_at IS NOT NULL
                      ORDER BY coalesce(o.deactivated_at, o.built_at) DESC, o.id LIMIT 1), false)
               FROM index_versions v WHERE v.tenant_id = $1 AND v.id = $2",
            same = self.same_scope()
        ))
        .bind(self.tenant)
        .bind(self.id)
        .bind(self.scope())
        .bind(keep)
        .fetch_one(&mut *conn)
        .await
        .map_err(storage_err)?;
        if named || self.held(conn).await? {
            return Ok(true);
        }
        // The version before the active one stays, so that going back is
        // possible, but not with passages of a document that shall be erased.
        Ok(previous
            && match self.documents(conn, ERASED).await? {
                Documents::Known(erased) => erased.is_empty(),
                Documents::Unknown => false,
            })
    }

    /// Whether it has a document with a hold in a content that no newer
    /// version with files has. The newest one with that content stays.
    async fn held(&self, conn: &mut PgConnection) -> Result<bool> {
        let held = match self.documents(conn, HELD).await? {
            Documents::Known(held) if held.is_empty() => return Ok(false),
            Documents::Known(held) => held,
            Documents::Unknown => return Ok(true),
        };
        let newer: Vec<(String, bool)> = sqlx::query_as(&format!(
            "SELECT o.id, o.filter_sources_sha256 IS NOT NULL FROM index_versions o
               JOIN index_versions v ON v.tenant_id = o.tenant_id AND v.id = $2
              WHERE o.tenant_id = $1 AND {same} AND (o.built_at, o.id) > (v.built_at, v.id)
                AND EXISTS (
                    SELECT FROM index_artifact_bindings b
                      JOIN index_artifacts a USING (tenant_id, index_version_id, artifact_id)
                     WHERE b.tenant_id = o.tenant_id AND b.index_version_id = o.id
                       AND b.slot = 'serving' AND a.state = 'verified')",
            same = self.same_scope()
        ))
        .bind(self.tenant)
        .bind(self.id)
        .bind(self.scope())
        .fetch_all(&mut *conn)
        .await
        .map_err(storage_err)?;
        let (recorded, older): (Vec<_>, Vec<_>) = newer.into_iter().partition(|(_, r)| *r);
        let ids = |versions: Vec<(String, bool)>| -> Vec<String> {
            versions.into_iter().map(|(id, _)| id).collect()
        };
        let (recorded, older) = (ids(recorded), ids(older));
        let (documents, digests): (Vec<_>, Vec<_>) = held.into_iter().unzip();
        sqlx::query_scalar(&format!(
            "SELECT EXISTS (
                 SELECT FROM unnest($4::text[], $5::text[]) AS d(source_id, source_hash)
                  WHERE NOT EXISTS (
                      SELECT FROM index_filter_sources s
                       WHERE s.tenant_id = $1 AND s.index_version_id = ANY($2)
                         AND s.source_id = d.source_id AND s.source_hash = d.source_hash)
                    AND NOT EXISTS (
                      SELECT FROM {passages} c
                       WHERE c.tenant_id = $1 AND {within} AND c.index_version_id = ANY($6)
                         AND c.source_id = d.source_id AND c.source_hash = d.source_hash))",
            passages = self.passages(),
            within = self.within(),
        ))
        .bind(self.tenant)
        .bind(recorded)
        .bind(self.scope())
        .bind(documents)
        .bind(digests)
        .bind(older)
        .fetch_one(conn)
        .await
        .map_err(storage_err)
    }

    /// The table with the passages.
    fn passages(&self) -> &'static str {
        match self.collection {
            Some(_) => "collection_chunks",
            None => "index_chunks",
        }
    }

    /// The passages `c` of the collection $3. A shape has no partition.
    fn within(&self) -> &'static str {
        match self.collection {
            Some(_) => "c.collection_id = $3",
            None => "$3::text IS NOT NULL",
        }
    }

    /// The documents of this version for which `rule` is true.
    async fn documents(&self, conn: &mut PgConnection, rule: &str) -> Result<Documents> {
        let any: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT FROM source_retention r WHERE r.tenant_id = $1 AND {rule})"
        ))
        .bind(self.tenant)
        .fetch_one(&mut *conn)
        .await
        .map_err(storage_err)?;
        if !any {
            return Ok(Documents::Known(Vec::new()));
        }
        if self.recorded {
            return sqlx::query_as(&format!(
                "SELECT s.source_id, s.source_hash FROM source_retention r
                   JOIN index_filter_sources s USING (tenant_id, source_id)
                  WHERE r.tenant_id = $1 AND s.index_version_id = $2 AND {rule}"
            ))
            .bind(self.tenant)
            .bind(self.id)
            .fetch_all(conn)
            .await
            .map(Documents::Known)
            .map_err(storage_err);
        }
        // With the passages of its base, some of which it replaces. To keep a
        // version too long is the safe side.
        let own = "c.index_version_id = ANY (ARRAY[$2, (SELECT passage_base($1, $2))])";
        let (passages, within) = (self.passages(), self.within());
        let known: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS (
                 SELECT FROM {passages} c WHERE c.tenant_id = $1 AND {within} AND {own})"
        ))
        .bind(self.tenant)
        .bind(self.id)
        .bind(self.scope())
        .fetch_one(&mut *conn)
        .await
        .map_err(storage_err)?;
        if !known {
            return Ok(Documents::Unknown);
        }
        sqlx::query_as(&format!(
            "SELECT r.source_id, p.source_hash FROM source_retention r
              CROSS JOIN LATERAL (
                  SELECT DISTINCT c.source_hash FROM {passages} c
                   WHERE c.tenant_id = $1 AND {within} AND {own}
                     AND c.source_id = r.source_id) p
              WHERE r.tenant_id = $1 AND {rule}"
        ))
        .bind(self.tenant)
        .bind(self.id)
        .bind(self.scope())
        .fetch_all(conn)
        .await
        .map(Documents::Known)
        .map_err(storage_err)
    }

    async fn has_bindings(&self, conn: &mut PgConnection) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT FROM index_artifact_bindings
                  WHERE tenant_id = $1 AND index_version_id = $2)",
        )
        .bind(self.tenant)
        .bind(self.id)
        .fetch_one(conn)
        .await
        .map_err(storage_err)
    }

    /// A version without any document has nothing that could be missing.
    async fn has_passages(&self, conn: &mut PgConnection) -> Result<bool> {
        let (passages, within) = (self.passages(), self.within());
        sqlx::query_scalar(&format!(
            "SELECT NOT EXISTS (
                        SELECT FROM index_passage_places p
                         WHERE p.tenant_id = $1 AND p.index_version_id = $2)
                AND (EXISTS (
                        SELECT FROM {passages} c
                         WHERE c.tenant_id = $1 AND {within}
                           AND c.index_version_id = ANY (ARRAY[$2, (SELECT passage_base($1, $2))]))
                  OR EXISTS (
                        SELECT FROM index_versions v
                         WHERE v.tenant_id = $1 AND v.id = $2
                           AND v.filter_sources_sha256 IS NOT NULL
                           AND NOT EXISTS (
                               SELECT FROM index_filter_sources s
                                WHERE s.tenant_id = $1 AND s.index_version_id = $2)))"
        ))
        .bind(self.tenant)
        .bind(self.id)
        .bind(self.scope())
        .fetch_one(conn)
        .await
        .map_err(storage_err)
    }

    /// The artifacts that are neither in use themselves nor part of one that
    /// is. An old index that only serves as a part of a newer one does not
    /// hold its own parts, because the newer one lists all that it needs.
    async fn unused(&self, conn: &mut PgConnection, keep: f64) -> Result<Vec<String>> {
        sqlx::query_scalar(&format!(
            "SELECT a.artifact_id FROM index_artifacts a
              WHERE a.tenant_id = $1 AND a.index_version_id = $2 AND a.state <> 'retired'
                AND NOT ({itself})
                AND NOT EXISTS (
                    SELECT FROM index_artifact_members m
                      JOIN index_artifacts h USING (tenant_id, index_version_id, artifact_id)
                     WHERE m.tenant_id = $1 AND m.part_index_version_id = $2
                       AND m.part_artifact_id = a.artifact_id
                       AND h.state <> 'retired' AND ({head}))",
            itself = in_use("a"),
            head = in_use("h"),
        ))
        .bind(self.tenant)
        .bind(self.id)
        .bind(keep)
        .fetch_all(conn)
        .await
        .map_err(storage_err)
    }
}

/// Whether the artifact `a` of tenant $1 is in use as an index of its own:
/// bound, made or bound within the last $3 seconds, still being published,
/// named by an execution that can be repeated, or under examination.
fn in_use(a: &str) -> String {
    format!(
        "greatest({a}.created_at, {a}.verified_at) > now() - make_interval(secs => $3)
         OR EXISTS (SELECT FROM index_artifact_bindings b
                     WHERE b.tenant_id = $1 AND b.index_version_id = {a}.index_version_id
                       AND b.artifact_id = {a}.artifact_id)
         OR EXISTS (SELECT FROM index_artifact_binding_events e
                     WHERE e.tenant_id = $1 AND e.index_version_id = {a}.index_version_id
                       AND {a}.artifact_id IN (e.from_artifact_id, e.to_artifact_id)
                       AND e.operation <> 'retire'
                       AND e.occurred_at > now() - make_interval(secs => $3))
         OR EXISTS (SELECT FROM index_build_attempts t
                     WHERE t.tenant_id = $1 AND t.index_version_id = {a}.index_version_id
                       AND t.state IN ('running', 'sealed'))
         OR EXISTS (SELECT FROM index_execution_artifacts x
                     WHERE x.tenant_id = $1 AND x.index_version_id = {a}.index_version_id
                       AND x.artifact_id = {a}.artifact_id)
         OR EXISTS (SELECT FROM artifact_integrity_pins p
                     WHERE p.tenant_id = $1 AND p.index_version_id = {a}.index_version_id
                       AND p.artifact_id = {a}.artifact_id AND p.state = 'blocked')"
    )
}
