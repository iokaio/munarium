// SPDX-License-Identifier: Apache-2.0
//! The serving set for one replica. The replica serves every tenant. Every
//! catalog, retention and integrity lookup stays within its selector's tenant.

use munarium_core::Result;
use sqlx::{PgPool, Row};

use crate::artifact_damage::PinAdmission;
use crate::storage_err;

pub struct Scope {
    pub tenant: String,
    pub kind: String,
    pub id: String,
    pub policy: String,
    pub selected: bool,
    pub targets: Vec<Target>,
}

pub struct Target {
    pub version: String,
    pub serving: bool,
    /// It waits until the search Servers have it open.
    pub waiting: bool,
    pub sources: Vec<Source>,
}

pub struct Source {
    pub pin: PinAdmission,
    pub state: String,
    pub engine: String,
    pub uri: String,
}

/// Read one statement snapshot. There is no saved high-water mark that could
/// skip a late commit. Re-evaluate deactivation horizons even without writes.
/// `Version::needed` in `index_removals.rs` counts the horizon from the same
/// time, `coalesce(deactivated_at, built_at)`. Change both together.
pub async fn scopes(pool: &PgPool, horizon: i64) -> Result<Vec<Scope>> {
    let rows = sqlx::query(
        r#"WITH denied AS MATERIALIZED (
               SELECT r.tenant_id, c.collection_id, r.source_id, coalesce(o.explicit,true) AS explicit
               FROM source_retention r
               JOIN collection_sources c USING(tenant_id,source_id)
               LEFT JOIN collection_source_binding_origins o USING(tenant_id,collection_id,source_id)
               WHERE r.denied
           ), required AS (
               SELECT s.tenant_id,s.scope_kind,s.scope_id,s.required_versions_policy,s.serving,
                      v.id AS version, v.active, v.built_at,
                      NOT (v.active OR (s.required_versions_policy='active_pinned_and_horizon'
                          AND v.activated_at IS NOT NULL
                          AND coalesce(v.deactivated_at,v.built_at)>now()-make_interval(secs=>$1)))
                          AS waiting
               FROM retrieval_rollout s
               LEFT JOIN index_versions v ON v.tenant_id=s.tenant_id
                 AND ((s.scope_kind='collection' AND v.collection_id=s.scope_id)
                   OR (s.scope_kind='shape' AND v.collection_id IS NULL AND v.shape_ref=s.scope_id))
                 AND (v.active OR (s.required_versions_policy='active_pinned_and_horizon'
                    AND v.activated_at IS NOT NULL
                    AND coalesce(v.deactivated_at,v.built_at)>now()-make_interval(secs=>$1))
                    OR (v.tenant_id,v.id) IN (
                        SELECT w.tenant_id,w.index_version_id FROM index_version_waits w
                         WHERE w.ended_because IS NULL))
                 AND NOT EXISTS (
                     SELECT FROM denied d WHERE d.tenant_id=v.tenant_id
                         AND d.collection_id=v.collection_id
                         AND (d.explicit OR NOT coalesce((v.manifest->'retention_exclusions') ? d.source_id,false))
                 )
               WHERE s.serving='datastore' OR s.prewarm_staged
           )
           SELECT v.tenant_id,v.scope_kind,v.scope_id,v.required_versions_policy,
                  v.serving='datastore' AS selected,v.version,slot.name='serving' AS serving_slot,coalesce(v.waiting,false) AS waiting,
                  a.index_version_id,a.artifact_id,a.engine_id,a.artifact_uri,a.state,
                  coalesce(p.generation,0) AS generation,p.active_incident_id
           FROM required v
           CROSS JOIN (VALUES ('serving'),('staged')) slot(name)
           LEFT JOIN index_artifact_bindings b ON b.tenant_id=v.tenant_id
             AND b.index_version_id=v.version AND b.slot=slot.name
           LEFT JOIN index_artifacts h ON h.tenant_id=b.tenant_id
             AND h.index_version_id=b.index_version_id AND h.artifact_id=b.artifact_id
           LEFT JOIN LATERAL (
               SELECT 0 AS part_no,h.index_version_id,h.artifact_id
               UNION ALL
               SELECT m.part_no,m.part_index_version_id,m.part_artifact_id
               FROM index_artifact_members m
               WHERE m.tenant_id=h.tenant_id AND m.index_version_id=h.index_version_id
                 AND m.artifact_id=h.artifact_id AND h.artifact_plan #> '{envelope,feature_bits}' ? 'parts.v1'
           ) member ON true
           LEFT JOIN index_artifacts a ON a.tenant_id=v.tenant_id
             AND a.index_version_id=member.index_version_id AND a.artifact_id=member.artifact_id
           LEFT JOIN artifact_integrity_pins p ON p.tenant_id=a.tenant_id
             AND p.index_version_id=a.index_version_id AND p.artifact_id=a.artifact_id
           ORDER BY v.tenant_id,v.scope_kind,v.scope_id,v.active DESC,v.built_at DESC,
                    v.version,slot.name,member.part_no"#,
    )
    .bind(horizon.max(0) as f64)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;

    let mut scopes: Vec<Scope> = Vec::new();
    for row in rows {
        let tenant: &str = row.get("tenant_id");
        let kind: &str = row.get("scope_kind");
        let id: &str = row.get("scope_id");
        let scope = match scopes.last_mut() {
            Some(s) if s.tenant == tenant && s.kind == kind && s.id == id => s,
            _ => scopes.push_mut(Scope {
                tenant: tenant.to_owned(),
                kind: kind.to_owned(),
                id: id.to_owned(),
                policy: row.get("required_versions_policy"),
                selected: row.get("selected"),
                targets: Vec::new(),
            }),
        };
        let Some(version) = row.get::<Option<String>, _>("version") else {
            continue;
        };
        let serving = row.get("serving_slot");
        let target = match scope.targets.last_mut() {
            Some(t) if t.version == version && t.serving == serving => t,
            _ => scope.targets.push_mut(Target {
                version,
                serving,
                waiting: row.get("waiting"),
                sources: Vec::new(),
            }),
        };
        if let Some(artifact_id) = row.get("artifact_id") {
            target.sources.push(Source {
                pin: PinAdmission {
                    index_version_id: row.get("index_version_id"),
                    artifact_id,
                    generation: row.get("generation"),
                    blocked_by: row.get("active_incident_id"),
                },
                engine: row.get("engine_id"),
                uri: row.get("artifact_uri"),
                state: row.get("state"),
            });
        }
    }
    Ok(scopes)
}

// Observations are sent as a complete replacement only on a change. A missing
// payload confirms the last successful publication by this process.
#[derive(serde::Serialize, Clone, PartialEq, Eq)]
pub struct Observation {
    pub tenant: String,
    pub version: String,
    pub artifact: String,
    pub engine: String,
    pub state: &'static str,
    pub bytes: Option<i64>,
}

pub struct Heartbeat<'a> {
    pub environment: &'a str,
    pub node: &'a str,
    pub role: &'a str,
    pub zone: Option<&'a str>,
    pub plane: String,
    pub revision: String,
    pub mode: &'a str,
    pub engines: Vec<String>,
    pub admission: &'a str,
    pub blocking: Vec<String>,
    pub used: i64,
    /// The largest artifact on the disk, and the space that is left there.
    pub largest: Option<i64>,
    pub free: Option<i64>,
    /// The group of a search Server and the lists that it knows.
    pub group: Option<&'a str>,
    pub lists: Vec<String>,
    pub boot: uuid::Uuid,
    pub stale_after: f64,
}

impl Heartbeat<'_> {
    /// One commit, including withdrawals. A failed write cannot make another
    /// artifact's stale observation fresh. Legacy reporters have no boot ID,
    /// or have overwritten only last_seen_at after a downgrade.
    pub async fn publish(&self, pool: &PgPool, observations: Option<&[Observation]>) -> Result<()> {
        let written = sqlx::query_scalar::<_,bool>(
        r#"WITH node AS (
            INSERT INTO retrieval_node_snapshots AS n
              (environment_id,node_id,plane,deployment_revision,retrieval_mode,
               compiled_engines,format_min,format_max,admission_state,blocking_scope_hashes,
               l1_used_bytes,l1_budget_bytes,local_root_health,started_at,last_seen_at,
               residency_boot,residency_confirmed_at,server_role,zone,
               l1_largest_bytes,l1_free_bytes,search_group,search_lists)
            VALUES ($1,$2,$3,$4,$5,$6,1,1,$7,$8,$9,0,'ok',now(),now(),$10,now(),$13,$14,
                    $15,$16,$17,$18)
            ON CONFLICT (environment_id,node_id) DO UPDATE SET
               plane=excluded.plane,deployment_revision=excluded.deployment_revision,
               retrieval_mode=excluded.retrieval_mode,compiled_engines=excluded.compiled_engines,
               admission_state=excluded.admission_state,blocking_scope_hashes=excluded.blocking_scope_hashes,
               l1_used_bytes=excluded.l1_used_bytes,l1_budget_bytes=0,local_root_health='ok',
               last_seen_at=now(),residency_boot=$10,residency_confirmed_at=now(),
               server_role=excluded.server_role,zone=excluded.zone,
               l1_largest_bytes=excluded.l1_largest_bytes,l1_free_bytes=excluded.l1_free_bytes,
               search_group=excluded.search_group,search_lists=excluded.search_lists
            WHERE $11::jsonb IS NOT NULL OR
                (n.residency_boot=$10 AND n.last_seen_at=n.residency_confirmed_at)
            RETURNING true
        ), observations AS MATERIALIZED (
            SELECT * FROM jsonb_to_recordset($11) AS t(tenant text,version text,
                artifact text,engine text,state text,bytes bigint)
        ), legacy AS (
            SELECT EXISTS (SELECT FROM retrieval_node_snapshots
                WHERE environment_id=$1 AND node_id<>$2
                  AND last_seen_at > now()-make_interval(secs=>$12)
                  AND (residency_boot IS NULL OR last_seen_at IS DISTINCT FROM residency_confirmed_at)) AS active
        ), withdrawn AS (
            DELETE FROM index_artifact_residency_snapshots r
            WHERE r.environment_id=$1 AND r.node_id=$2 AND $11 IS NOT NULL
              AND NOT EXISTS (SELECT FROM observations o WHERE o.tenant=r.tenant_id
                     AND o.version=r.index_version_id AND o.artifact=r.artifact_id)
        ), changed AS (
            INSERT INTO index_artifact_residency_snapshots AS r
                (environment_id,node_id,tenant_id,index_version_id,artifact_id,engine_id,
                 residency_state,local_bytes,last_seen_at,residency_boot)
            SELECT $1,$2,tenant,version,artifact,engine,state,bytes,now(),$10 FROM observations
            ON CONFLICT (environment_id,node_id,tenant_id,index_version_id,artifact_id)
            DO UPDATE SET engine_id=excluded.engine_id,residency_state=excluded.residency_state,
                local_bytes=excluded.local_bytes,last_seen_at=now(),residency_boot=$10
            WHERE (r.engine_id,r.residency_state,r.local_bytes,r.residency_boot)
                IS DISTINCT FROM (excluded.engine_id,excluded.residency_state,excluded.local_bytes,$10)
                OR (SELECT active FROM legacy)
        ), compatibility AS (
            UPDATE index_artifact_residency_snapshots SET last_seen_at=now()
            WHERE $11 IS NULL AND (SELECT active FROM legacy) AND EXISTS(SELECT FROM node)
              AND environment_id=$1 AND node_id=$2 AND residency_boot=$10
        )
        SELECT EXISTS(SELECT FROM node)"#)
        .bind(self.environment).bind(self.node).bind(&self.plane).bind(&self.revision)
        .bind(self.mode).bind(&self.engines).bind(self.admission).bind(&self.blocking)
        .bind(self.used).bind(self.boot).bind(observations.map(sqlx::types::Json))
        .bind(self.stale_after).bind(self.role).bind(self.zone)
        .bind(self.largest).bind(self.free).bind(self.group).bind(&self.lists).fetch_one(pool).await.map_err(storage_err)?;
        if !written {
            return Err(munarium_core::KernelError::Storage(
                "residency reporter changed".into(),
            ));
        }
        Ok(())
    }
}
