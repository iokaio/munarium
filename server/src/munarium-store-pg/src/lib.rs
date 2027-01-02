// SPDX-License-Identifier: Apache-2.0
//! PostgreSQL StorageBackend.
//!
//! Semantics contract: identical to `munarium-store-mem` — the conformance suite
//! runs the same scenarios against both, and reads resolve through the SAME
//! `munarium-core` reference functions (`ledger::resolve_slice`,
//! `promises::status_as_of`), so the two backends cannot drift apart.
//!
//! Write path: `append_claim` opens a transaction, takes `SELECT ... FOR
//! UPDATE` on the lineage root's `lineage_heads` row (the Postgres equivalent
//! of SQLite's BEGIN IMMEDIATE — serializes writers per lineage), computes
//! the chain head inside the lock, enforces `expected_head`, then inserts the
//! ledger event AND the claims-projection row in the same transaction.
//!
//! Tenancy: a `PgStore` handle is scoped to ONE tenant at construction (the
//! `TenantScopedStore` pattern) — every query carries the tenant predicate by
//! construction. Demo posture: single database, `tenant_id` column;
//! production posture (db-per-tenant per cell) swaps the pool router above
//! this type, not the queries.
//!
//! Facts are resolved in SQL for a read with a scope or a limit and in Rust for
//! a read of all facts (`visible_claims`). Both give the same result.

// Production code returns typed errors instead of panicking; tests are exempt.
// The policy, its two exemptions and the per-site record are in
// server/docs/panic-boundaries.md (P15/R32).
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]

use async_trait::async_trait;
use claim_buckets::TABLE_FIRST;
use claim_values::{known, CLAIM_TYPES, PROVENANCES, STATUSES};
use munarium_core::ledger::{resolve_slice, FactQuery};
use munarium_core::storage::{NewClaim, StorageBackend};
use munarium_core::types::*;
use munarium_core::{KernelError, Result};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::collections::{BTreeMap, HashMap};

pub const DEFAULT_TENANT: &str = "tenant-default";

#[cfg(test)]
mod crash_recovery;
#[cfg(test)]
mod fact_reads;
#[cfg(test)]
mod gate_reads_tests;
#[cfg(test)]
mod integer_boundaries;
#[cfg(test)]
mod own_database;
#[cfg(test)]
mod tenant_rows;

pub mod access_tokens;
pub mod application_workloads;
pub mod applications;
pub mod artifact_damage;
pub mod artifacts;
pub mod attempts;
pub mod audit_export;
pub mod audit_reads;
pub mod audit_refusals;
pub mod audit_split;
pub mod authoring_drafts;
pub mod budget;
pub mod bulk;
pub mod capacity;
pub mod carried;
pub mod certified_answers;
pub mod certified_notices;
pub mod chronology_rules;
mod claim_buckets;
pub mod claim_parts;
pub mod claim_values;
pub mod cleanup;
pub mod collections;
pub mod command_receipts;
pub mod compute;
pub mod console_approvals;
pub mod console_audit;
pub mod console_bootstrap;
pub mod console_oidc_attempts;
pub mod console_sessions;
pub mod console_sign_in;
pub mod curation;
pub mod document_defaults;
pub mod evaluations;
pub mod evidence;
pub mod evidence_reads;
pub mod fleet;
pub mod form_key;
pub mod gate_reads;
pub mod governance;
pub mod idempotency;
pub mod index_removals;
pub mod inference;
pub mod installation;
pub mod interaction_archive;
pub mod interaction_bodies;
mod interaction_preflight;
pub mod interactions;
pub mod job_failure;
pub mod jobs;
pub mod max_tokens;
pub mod mcp_calls;
pub mod mcp_token_attempts;
pub mod mcp_tool_sets;
pub mod metered;
pub mod migrate;
pub mod money;
pub mod object_check;
pub mod original_moves;
pub mod original_reads;
pub mod original_restore;
pub mod original_retirement;
pub mod original_switch;
pub mod original_writers;
pub mod partitions;
pub mod platform_authority;
pub mod position;
pub mod prepare;
pub mod provider_configs;
pub mod provider_rate;
pub mod quota;
pub mod quota_holds;
pub mod quota_policies;
pub mod report_windows;
pub mod reports;
pub mod rollout;
pub mod run_leases;
pub mod runbook_runs;
pub mod runbooks;
pub mod search_deadline;
pub mod search_servers;
pub mod session;
pub mod session_ranges;
pub mod session_removal;
pub mod session_turns;
pub mod sessions;
pub mod shapes;
mod snapshot;
pub mod source_retention;
pub mod sources;
pub mod storage_report;
pub mod stored_settings;
pub mod turn_decisions;
pub mod upkeep;
pub mod vocabularies;
pub mod vocabulary_corpus;
pub mod vocabulary_turns;
pub mod warmer;
pub use artifacts::{ArtifactCatalog, ArtifactState, BindingSlot, InsertOutcome};
pub use attempts::{AttemptMode, AttemptState, BuildAttempts, ClaimOutcome};
pub use budget::PgBudgetStore;
pub use evidence::PgEvidenceStore;
pub use max_tokens::PgMaxTokensStore;
pub use rollout::{PlaneExpectations, RolloutSelector};
pub use sources::PgSourceStore;

/// Start a single-table statement with the tenant bound at $1. Supply
/// static SQL up to (but excluding) WHERE, then append filters with AND.
pub(crate) fn tenant_query<'a>(
    statement: &'static str,
    tenant: &'a str,
) -> sqlx::QueryBuilder<'a, Postgres> {
    let mut query = sqlx::QueryBuilder::new(statement);
    query.push(" WHERE tenant_id = ").push_bind(tenant);
    query
}

pub(crate) fn storage_err(e: sqlx::Error) -> KernelError {
    source_retention::storage_or_denied(e)
}

/// Connection errors can include parsed URI components, query option values or
/// host details from the connection string; return fixed failure categories
/// instead of forwarding driver text.
fn connect_err(error: sqlx::Error) -> KernelError {
    let message = match error {
        sqlx::Error::Configuration(_) => "invalid PostgreSQL connection configuration",
        sqlx::Error::PoolTimedOut => "PostgreSQL connection pool timed out",
        sqlx::Error::Tls(_) => "PostgreSQL TLS connection failed",
        sqlx::Error::Database(e) if e.message().contains("startup parameter") => {
            "a connection pooler refused the connection; a transaction pooler needs \
             MUNARIUM_DATABASE_DIRECT_URL with the address of PostgreSQL itself"
        }
        sqlx::Error::Database(_) => "PostgreSQL rejected the connection",
        sqlx::Error::Io(_) => "PostgreSQL connection I/O failed",
        _ => "PostgreSQL connection failed",
    };
    KernelError::Storage(message.into())
}

/// Persisted unsigned fields are bounded by PostgreSQL's signed BIGINT.
/// Keep the existing storage-error mapping used for token reservations.
pub(crate) fn pg_bigint(value: impl TryInto<i64>, field: &str) -> Result<i64> {
    value.try_into().map_err(|_| bigint_range_error(field))
}

fn bigint_range_error(field: &str) -> KernelError {
    KernelError::Storage(format!("{field} exceeds PostgreSQL BIGINT"))
}

fn unsigned_bigint(value: i64, field: &str) -> Result<u64> {
    u64::try_from(value)
        .map_err(|_| KernelError::Storage(format!("negative {field} in PostgreSQL BIGINT")))
}

/// The number after `last`, the highest one given in the lineage.
fn next_seq(last: Seq) -> Result<i64> {
    pg_bigint(last, "seq")?
        .checked_add(1)
        .ok_or_else(|| bigint_range_error("seq"))
}

/// A pin is an inclusive upper bound, not a value to persist. Values above
/// BIGINT::MAX include every storable sequence, matching the in-memory store.
fn pg_pin(pin: Option<Seq>) -> Option<i64> {
    pin.map(|value| i64::try_from(value).unwrap_or(i64::MAX))
}

async fn migrate_pool(pool: &PgPool) -> Result<()> {
    let mut conn = pool.acquire().await.map_err(storage_err)?;
    migrate::run(&mut conn, None, false).await?;
    Ok(())
}

#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
    tenant_id: String,
    gate_reads: gate_reads::GateReads,
    replicas: Option<std::sync::Arc<position::ReplicaReads>>,
    claims: std::sync::Arc<claim_buckets::ClaimParts>,
    meter: Option<std::sync::Arc<dyn metered::RowMeter>>,
}

impl PgStore {
    /// Connects with the default pool size (10 — matches the documented
    /// MUNARIUM_DB_MAX_CONNS default; tests and tools use this form). The
    /// server passes its configured size via `connect_with_pool_size`.
    pub async fn connect(database_url: &str, tenant_id: &str) -> Result<Self> {
        Self::connect_with_pool_size(database_url, tenant_id, 10).await
    }

    /// Connects for a command that is not meant to update the database. An
    /// empty database gets its schema, as at the start of a Server.
    pub async fn connect_current(database_url: &str, tenant_id: &str) -> Result<Self> {
        let pool = session::pool_options()
            .max_connections(10)
            .connect(database_url)
            .await
            .map_err(connect_err)?;
        let mut conn = pool.acquire().await.map_err(storage_err)?;
        let status = migrate::status(&mut conn).await?;
        drop(conn);
        if status.needs_update() {
            return Err(KernelError::InvalidInput(format!(
                "the database is from an earlier release and lacks {} migrations; run \
                 `munarium-server migrate` first",
                status.pending.len()
            )));
        }
        if !status.pending.is_empty() {
            migrate_pool(&pool).await?;
        }
        Self::open(pool, tenant_id).await
    }

    /// Connects, runs pending migrations, and returns a handle scoped to
    /// `tenant_id` (creating the tenant row if new). Pool sizing note: the
    /// append path holds a connection for `locked_head`'s FOR UPDATE
    /// transaction, so `max_conns` below 2 deadlocks writers against any
    /// concurrent work (config.rs enforces the floor for the server).
    pub async fn connect_with_pool_size(
        database_url: &str,
        tenant_id: &str,
        max_conns: u32,
    ) -> Result<Self> {
        Self::connect_with_replica(database_url, tenant_id, max_conns, None).await
    }

    /// Attach the optional history check to each new primary connection.
    pub async fn connect_with_replica(
        database_url: &str,
        tenant_id: &str,
        max_conns: u32,
        reads: Option<&std::sync::Arc<position::ReplicaReads>>,
    ) -> Result<Self> {
        Self::connect_primary(database_url, tenant_id, max_conns, reads, true).await
    }

    /// The same where the role of `database_url` does not own the database and
    /// no pooler stands between: migrations run at `owner_url`, which leads to
    /// the same PostgreSQL. That connection is closed before the pool opens, so
    /// no request runs with the owner's role.
    pub async fn connect_beside_owner(
        database_url: &str,
        owner_url: &str,
        tenant_id: &str,
        max_conns: u32,
        reads: Option<&std::sync::Arc<position::ReplicaReads>>,
    ) -> Result<Self> {
        let owner = session::pool_options()
            .max_connections(1)
            .connect(owner_url)
            .await
            .map_err(connect_err)?;
        migrate_pool(&owner).await?;
        owner.close().await;
        Self::connect_primary(database_url, tenant_id, max_conns, reads, false).await
    }

    async fn connect_primary(
        database_url: &str,
        tenant_id: &str,
        max_conns: u32,
        reads: Option<&std::sync::Arc<position::ReplicaReads>>,
        migrate: bool,
    ) -> Result<Self> {
        let options = reads.map_or_else(
            session::pool_options,
            position::ReplicaReads::primary_options,
        );
        let pool = options
            .max_connections(max_conns)
            .connect(database_url)
            .await
            .map_err(connect_err)?;
        if migrate {
            migrate_pool(&pool).await?;
        }
        if let Some(reads) = reads {
            reads.register(&pool).await;
        }
        let mut store = Self::open(pool, tenant_id).await?;
        store.replicas = reads.cloned();
        Ok(store)
    }

    /// The same through a transaction pooler. Migrations hold a lock of their
    /// session, so they run at `direct_url`, which reaches PostgreSQL itself.
    pub async fn connect_through_pooler(
        pooler_url: &str,
        direct_url: &str,
        tenant_id: &str,
        max_conns: u32,
    ) -> Result<Self> {
        Self::connect_through_pooler_with_replica(
            pooler_url, direct_url, tenant_id, max_conns, None,
        )
        .await
    }

    /// The direct connection owns migrations and registers the writer. Never
    /// set session options on a connection that a pooler can reassign.
    pub async fn connect_through_pooler_with_replica(
        pooler_url: &str,
        direct_url: &str,
        tenant_id: &str,
        max_conns: u32,
        reads: Option<&std::sync::Arc<position::ReplicaReads>>,
    ) -> Result<Self> {
        let direct = session::pool_options()
            .max_connections(1)
            .connect(direct_url)
            .await
            .map_err(connect_err)?;
        let pool = session::connect_pooler(pooler_url, max_conns)
            .await
            .map_err(connect_err)?
            .map_err(KernelError::InvalidInput)?;
        position::ReplicaReads::check_writer_pair(&direct, &pool, reads.map(AsRef::as_ref)).await?;
        migrate_pool(&direct).await?;
        if let Some(reads) = reads {
            reads.register(&direct).await;
        }
        direct.close().await;
        let mut store = Self::open(pool, tenant_id).await?;
        store.replicas = reads.cloned();
        Ok(store)
    }

    async fn open(pool: PgPool, tenant_id: &str) -> Result<Self> {
        let add = || {
            sqlx::query(
                "INSERT INTO tenants (id, slug) VALUES ($1, $1) ON CONFLICT (id) DO NOTHING",
            )
            .bind(tenant_id)
            .execute(&pool)
        };
        // Where two processes add a new tenant at the same moment, the unique
        // slug can refuse one of them. The other has committed by then, so the
        // same statement finds the id. An id that is the slug of another tenant
        // is refused again: the start fails here and not at the first fact.
        let added = match add().await {
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => add().await,
            added => added,
        };
        added.map_err(storage_err)?;
        let claims = claim_buckets::ClaimParts::default();
        claims.learn(&pool).await?;
        Ok(Self {
            pool,
            tenant_id: tenant_id.to_string(),
            gate_reads: Default::default(),
            replicas: None,
            claims: claims.into(),
            meter: None,
        })
    }

    /// How appends over this handle, and over those made from it, read for
    /// their gates.
    pub fn with_gate_reads(mut self, reads: gate_reads::GateReads) -> Self {
        self.gate_reads = reads;
        self
    }

    /// Counts the rows of facts, findings and views that this handle reads.
    /// Without room for a row the read fails with `Overloaded`. A handle that
    /// `with_tenant` makes counts nothing.
    pub fn with_meter(mut self, meter: std::sync::Arc<dyn metered::RowMeter>) -> Self {
        self.meter = Some(meter);
        self
    }

    fn meter(&self) -> metered::Meter<'_> {
        self.meter.as_deref()
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// A handle for another tenant over the SAME pool (the server derives
    /// per-request handles from one connected base store). It does not ask the
    /// database, so a request that only reads writes nothing. The writes that
    /// need the tenant row make it: the first version of a lineage and the
    /// enrollment of an authority.
    pub fn with_tenant(&self, tenant_id: &str) -> Self {
        Self {
            pool: self.pool.clone(),
            tenant_id: tenant_id.to_string(),
            gate_reads: self.gate_reads,
            replicas: self.replicas.clone(),
            claims: self.claims.clone(),
            meter: None,
        }
    }

    /// Where the claims of a version are. Ask before a transaction begins.
    async fn place(&self, version_id: &str) -> Result<claim_buckets::Place> {
        self.claims
            .of_version(&self.pool, &self.tenant_id, version_id)
            .await
    }

    /// Append under the ordinary lineage lock without committing. The caller may
    /// add related PostgreSQL writes, then commit all of them together. Dropping
    /// the returned transaction rolls back the append and its head update.
    /// Acquire any related row locks AFTER this lineage lock, and do not borrow
    /// another pool connection while holding the transaction.
    pub async fn append_claims_uncommitted(
        &self,
        version_id: &str,
        claims: Vec<NewClaim>,
        expected_head: Option<Seq>,
    ) -> Result<(Transaction<'static, Postgres>, Vec<Claim>)> {
        self.append_in_one_call(version_id, claims, expected_head, None)
            .await
    }

    /// The whole batch in one call under the lineage lock (migration 0176):
    /// every claim lands or none does, with consecutive seqs above every
    /// number given in the lineage. `findings` belong to gates that ran at
    /// `expected_head`.
    async fn append_in_one_call(
        &self,
        version_id: &str,
        claims: Vec<NewClaim>,
        expected_head: Option<Seq>,
        findings: Option<&[GateFinding]>,
    ) -> Result<(Transaction<'static, Postgres>, Vec<Claim>)> {
        if claims.is_empty() {
            return Ok((self.pool.begin().await.map_err(storage_err)?, Vec::new()));
        }
        // Nothing may acquire a second pool connection while the transaction
        // holds one, or the pool deadlocks at max_connections concurrent
        // writers. So read the chain and the policy before it begins.
        let chain_pairs = self.lineage_chain(version_id).await?;
        let root = &chain_pairs[0].1;
        let chain: Vec<&str> = chain_pairs.iter().map(|(id, _)| id.as_str()).collect();
        let origins = claims
            .iter()
            .map(|c| c.origin.as_ref().map(serde_json::to_value).transpose())
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| KernelError::Storage(format!("claim origin did not serialize: {e}")))?;
        for _ in 0..ATTEMPTS {
            let stored = self.stored_policy(version_id).await?;
            let place = self.place(version_id).await?;
            let ids: Vec<String> = claims
                .iter()
                .map(|_| claim_buckets::new_id(place.bucket))
                .collect();
            let bodies = event_bodies(stored.as_deref(), &ids, &claims, &origins)?;
            let mut tx = self.pool.begin().await.map_err(storage_err)?;
            let text = |field: fn(&NewClaim) -> &str| claims.iter().map(field).collect::<Vec<_>>();
            let optional =
                |field: fn(&NewClaim) -> Option<&str>| claims.iter().map(field).collect::<Vec<_>>();
            let found = findings.unwrap_or_default();
            let result: Appended = sqlx::query_as(
                "SELECT outcome, head, first_seq, missing_id FROM append_claims_in_parts(
                     $1, $2, $3, $4, $5, $6::jsonb, $7, $8, $9, $10, $11, $12, $13, $14, $15,
                     $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27)",
            )
            .bind(&self.tenant_id)
            .bind(version_id)
            .bind(root)
            .bind(&chain)
            // No head is negative, so a value above BIGINT is a conflict.
            .bind(expected_head.map(|head| i64::try_from(head).unwrap_or(-1)))
            .bind(&stored)
            .bind(&place.tables)
            .bind(&ids)
            .bind(&bodies)
            .bind(text(|c| claim_type_str(c.claim_type)))
            .bind(text(|c| &c.subject))
            .bind(text(|c| &c.key))
            .bind(text(|c| &c.value))
            .bind(optional(|c| c.scope_path.as_deref()))
            .bind(text(|c| status_str(c.status)))
            .bind(text(|c| provenance_str(c.provenance)))
            .bind(optional(|c| c.supersedes_id.as_deref()))
            .bind(optional(|c| c.entity_id.as_deref()))
            .bind(
                claims
                    .iter()
                    .map(|c| c.evidence.as_ref().map(sqlx::types::Json))
                    .collect::<Vec<_>>(),
            )
            .bind(claims.iter().map(|c| c.confidence).collect::<Vec<_>>())
            .bind(optional(|c| c.shape_ref.as_deref()))
            .bind(&origins)
            .bind(found.iter().map(|f| &*f.rule_id).collect::<Vec<_>>())
            .bind(
                found
                    .iter()
                    .map(|f| severity_text(f.severity))
                    .collect::<Vec<_>>(),
            )
            .bind(found.iter().map(|f| &*f.message).collect::<Vec<_>>())
            .bind(
                found
                    .iter()
                    .map(|f| f.scope_path.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                found
                    .iter()
                    .map(|f| f.detail.as_ref().map(sqlx::types::Json))
                    .collect::<Vec<_>>(),
            )
            .fetch_one(&mut *tx)
            .await
            .map_err(storage_err)?;
            if result.outcome == "ok" {
                let first = result
                    .first_seq
                    .ok_or_else(|| KernelError::Storage("an append returned no number".into()))?;
                let first = unsigned_bigint(first, "seq")?;
                let out = (first..)
                    .zip(ids)
                    .zip(claims)
                    .map(|((seq, id), claim)| stored_claim(version_id, seq, id, claim))
                    .collect();
                return Ok((tx, out));
            }
            // Leave no transaction that is marked as a governance writer.
            tx.rollback().await.map_err(storage_err)?;
            let actual = unsigned_bigint(result.head.unwrap_or(0), "head")?;
            match result.outcome.as_str() {
                "conflict" => {
                    return Err(KernelError::HeadConflict {
                        expected: expected_head.unwrap_or(actual),
                        actual,
                    })
                }
                "no_claim" => {
                    return Err(KernelError::NotFound {
                        kind: "claim",
                        id: result.missing_id.unwrap_or_default(),
                    })
                }
                "range" => return Err(bigint_range_error("seq")),
                "no_root" => return Err(storage_err(sqlx::Error::RowNotFound)),
                // Findings made under one policy must not be stored under
                // another: the command has to run its gates again.
                "policy" if findings.is_some() => {
                    return Err(KernelError::HeadConflict {
                        expected: actual,
                        actual,
                    })
                }
                "policy" => {}
                // The next attempt makes IDs and events of the new form.
                "parts" => self.claims.learn(&self.pool).await?,
                other => {
                    return Err(KernelError::Storage(format!(
                        "unknown append outcome '{other}'"
                    )))
                }
            }
        }
        Err(KernelError::Storage(
            "the governance policy or the table changed during the append".into(),
        ))
    }

    /// The fields of the version metadata that its policy is read from, as JSON.
    async fn stored_policy(&self, version_id: &str) -> Result<Option<String>> {
        sqlx::query_scalar(
            "SELECT CASE WHEN metadata->'governance_policy' IS NOT NULL THEN jsonb_build_object(
                 'governance_policy', metadata->'governance_policy',
                 'governance_revision', metadata->'governance_revision')::text END
               FROM memory_versions WHERE tenant_id = $1 AND id = $2",
        )
        .bind(&self.tenant_id)
        .bind(version_id)
        .fetch_one(&self.pool)
        .await
        .map_err(storage_err)
    }

    async fn findings_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        version_id: &str,
        seq: Seq,
        findings: &[GateFinding],
    ) -> Result<()> {
        let seq = pg_bigint(seq, "seq")?;
        for f in findings {
            sqlx::query("INSERT INTO gate_findings (tenant_id, version_id, seq, rule_id, severity, message, scope_path, detail) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
                .bind(&self.tenant_id).bind(version_id).bind(seq).bind(&f.rule_id).bind(severity_text(f.severity))
                .bind(&f.message).bind(&f.scope_path).bind(&f.detail).execute(&mut **tx).await.map_err(storage_err)?;
        }
        Ok(())
    }

    /// Version chain root -> leaf for `version_id` (recursive parent walk).
    async fn lineage_chain(&self, version_id: &str) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            r#"
            WITH RECURSIVE chain AS (
                SELECT id, parent_id, lineage_root_id, metadata, 0 AS depth
                  FROM memory_versions
                 WHERE tenant_id = $1 AND id = $2
                UNION ALL
                SELECT v.id, v.parent_id, v.lineage_root_id, v.metadata, chain.depth + 1
                  FROM memory_versions v
                  JOIN chain ON v.id = chain.parent_id AND v.tenant_id = $1
            )
            SELECT id, lineage_root_id, metadata FROM chain ORDER BY depth DESC
            "#,
        )
        .bind(&self.tenant_id)
        .bind(version_id)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_err)?;
        if rows.is_empty() {
            return Err(KernelError::NotFound {
                kind: "version",
                id: version_id.to_string(),
            });
        }
        let mut chain = Vec::with_capacity(rows.len());
        for r in rows {
            let meta: Option<sqlx::types::Json<munarium_core::json::LiteralValue>> =
                r.get("metadata");
            munarium_core::governance::GovernancePolicy::from_stored_metadata(
                meta.as_ref().map(|m| &m.0 .0),
            )?;
            chain.push((r.get("id"), r.get("lineage_root_id")));
        }
        Ok(chain)
    }

    /// Chain head = MAX(seq) across every seq-stamped store, computed inside
    /// the given transaction (so it is stable under the lineage_heads lock).
    async fn chain_head_tx(
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: &str,
        claims: &str,
        chain: &[String],
    ) -> Result<Seq> {
        let row = sqlx::query(&format!(
            r#"
            SELECT GREATEST(
                COALESCE((SELECT MAX(n.seq) FROM unnest($2) AS v(id) CROSS JOIN LATERAL (
                              SELECT MAX(c.seq) AS seq FROM {claims} AS c
                               WHERE c.tenant_id = $1 AND c.version_id = v.id) AS n), 0),
                COALESCE((SELECT MAX(seq) FROM anchors
                           WHERE tenant_id = $1 AND version_id = ANY($2)), 0),
                COALESCE((SELECT MAX(GREATEST(seq, COALESCE(fulfilled_seq, 0))) FROM promises
                           WHERE tenant_id = $1 AND version_id = ANY($2)), 0),
                COALESCE((SELECT MAX(seq) FROM mesh_counters
                           WHERE tenant_id = $1 AND version_id = ANY($2)), 0)
            ) AS head
            "#
        ))
        .bind(tenant_id)
        .bind(chain)
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)?;
        unsigned_bigint(row.get("head"), "head")
    }

    /// Opens a transaction holding the lineage_heads FOR UPDATE lock. The
    /// chain and root are resolved BEFORE the transaction begins — nothing may
    /// acquire a second pool connection while the transaction holds one, or the
    /// pool deadlocks at max_connections concurrent writers.
    async fn locked_head(&self, version_id: &str) -> Result<Locked> {
        let chain_pairs = self.lineage_chain(version_id).await?;
        let root = chain_pairs[0].1.clone();
        let chain: Vec<String> = chain_pairs.into_iter().map(|(id, _)| id).collect();
        let claims = self.place(version_id).await?.source();

        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        let given: i64 = sqlx::query_scalar(
            "SELECT GREATEST(current_seq, other_seq) FROM lineage_heads
              WHERE tenant_id = $1 AND lineage_root_id = $2 FOR UPDATE",
        )
        .bind(&self.tenant_id)
        .bind(&root)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_err)?;
        let head = Self::chain_head_tx(&mut tx, &self.tenant_id, &claims, &chain).await?;
        sqlx::query("SELECT set_config('munarium.governance_writer', '1', true)")
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        let last = head.max(unsigned_bigint(given, "current_seq")?);
        Ok(Locked {
            tx,
            claims,
            chain,
            root,
            head,
            last,
        })
    }
}

/// How often an append is tried whose policy changes meanwhile, or whose table is
/// divided.
const ATTEMPTS: usize = 4;

/// The result of the database function `append_claims_in_parts`.
#[derive(sqlx::FromRow)]
struct Appended {
    outcome: String,
    head: Option<i64>,
    first_seq: Option<i64>,
    missing_id: Option<String>,
}

/// One ledger event for each claim. The database adds `observed_head`.
fn event_bodies(
    policy: Option<&str>,
    ids: &[String],
    claims: &[NewClaim],
    origins: &[Option<serde_json::Value>],
) -> Result<Vec<serde_json::Value>> {
    let metadata: Option<munarium_core::json::LiteralValue> = policy
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| KernelError::Storage(format!("the stored policy did not parse: {e}")))?;
    let policy = munarium_core::governance::GovernancePolicy::from_stored_metadata(
        metadata.as_ref().map(|m| &m.0),
    )?;
    let revision = policy.revision()?;
    Ok(ids
        .iter()
        .zip(claims)
        .zip(origins)
        .map(|((id, claim), origin)| {
            serde_json::json!({
                "claim_id": id,
                "claim_type": claim_type_str(claim.claim_type),
                "normalized": munarium_core::ledger::normalize_claim(
                    &claim.subject,
                    &claim.key,
                    &claim.value,
                ),
                "event_schema_version": 2,
                "subject": claim.subject,
                "key": claim.key,
                "value": claim.value,
                "governance_revision": revision,
                "governance_policy": policy,
                "scope_path": claim.scope_path,
                "provenance": provenance_str(claim.provenance),
                "entity_id": claim.entity_id,
                "evidence": claim.evidence,
                "confidence": claim.confidence,
                "shape_ref": claim.shape_ref,
                "status": status_str(claim.status),
                "supersedes_id": claim.supersedes_id,
                "origin": origin,
            })
        })
        .collect())
}

fn stored_claim(version_id: &str, seq: Seq, id: String, claim: NewClaim) -> Claim {
    Claim {
        id,
        version_id: version_id.to_string(),
        seq,
        claim_type: claim.claim_type,
        subject: claim.subject,
        key: claim.key,
        value: claim.value,
        scope_path: claim.scope_path,
        status: claim.status,
        provenance: claim.provenance,
        supersedes_id: claim.supersedes_id,
        entity_id: claim.entity_id,
        evidence: claim.evidence,
        confidence: claim.confidence,
        shape_ref: claim.shape_ref,
        origin: claim.origin,
    }
}

/// A lineage under its lock.
struct Locked {
    tx: Transaction<'static, Postgres>,
    /// The tables with its claims.
    claims: String,
    /// Version ids, root to leaf.
    chain: Vec<String>,
    root: String,
    /// The highest number that a read of this version sees. `expected_head`
    /// is compared with it.
    head: Seq,
    /// The highest number given in the lineage, also by a version that this
    /// one does not see. New numbers are above it (migration 0145).
    last: Seq,
}

/// The facts of a checked chain that `q` asks for. `claims` are the tables with
/// its claims, here and below.
pub(crate) async fn visible_claims(
    db: &mut sqlx::PgConnection,
    tenant: &str,
    claims: &str,
    chain: &[String],
    q: &FactQuery,
    meter: metered::Meter<'_>,
) -> Result<Vec<Claim>> {
    let chain: Vec<_> = chain.iter().map(|id| (id.clone(), Seq::MAX)).collect();
    primary_claims(db, tenant, claims, &chain, q, meter).await
}

async fn primary_claims(
    db: &mut sqlx::PgConnection,
    tenant: &str,
    claims: &str,
    chain: &[(String, Seq)],
    q: &FactQuery,
    meter: metered::Meter<'_>,
) -> Result<Vec<Claim>> {
    match facts_up_to(db, tenant, claims, chain, q, meter).await? {
        Some(facts) => Ok(facts),
        None => Ok(all_claims(db, tenant, claims, chain, q, meter).await?),
    }
}

// Preserve the driver class until the route knows which pool failed.
#[derive(Debug)]
pub(crate) enum FactError {
    Driver(sqlx::Error),
    Decode(KernelError),
    /// The meter had no room for the next row.
    Refused,
}

impl From<FactError> for KernelError {
    fn from(error: FactError) -> Self {
        match error {
            FactError::Driver(e) => storage_err(e),
            FactError::Decode(e) => e,
            FactError::Refused => {
                KernelError::Overloaded("no memory for the rows of this read".into())
            }
        }
    }
}

/// The same, where a read sees each version only up to the number beside it, as
/// if later claims did not exist. Such a claim also replaces no other. A pin in
/// `q` applies as well. For a standby these are the heads of the versions on the
/// primary: what it has replayed beyond them is left out.
///
/// It sends one statement. `None` says that the claims are not checked in the
/// database that it asked. Then `visible_claims` can answer with a second
/// statement, which reads the whole lineage, so send that to the primary.
///
/// A read with a scope or a limit uses `part_of_claims`. A read of all facts is
/// faster with the rule applied here, and its time grows with the lineage.
///
/// The numbers of one version differ, but a parent and its child can have the
/// same number. Such claims are in the order of their IDs in both forms.
pub(crate) async fn facts_up_to(
    db: &mut sqlx::PgConnection,
    tenant: &str,
    claims: &str,
    chain: &[(String, Seq)],
    q: &FactQuery,
    meter: metered::Meter<'_>,
) -> std::result::Result<Option<Vec<Claim>>, FactError> {
    // PostgreSQL refuses a text parameter with NUL. No stored scope has one.
    let in_sql = match &q.scope_prefix {
        Some(prefix) => !prefix.contains('\0'),
        None => q.limit.is_some(),
    };
    if in_sql {
        part_of_claims(db, tenant, claims, chain, q, meter).await
    } else {
        all_claims(db, tenant, claims, chain, q, meter)
            .await
            .map(Some)
    }
}

async fn all_claims(
    db: &mut sqlx::PgConnection,
    tenant: &str,
    claims: &str,
    chain: &[(String, Seq)],
    q: &FactQuery,
    meter: metered::Meter<'_>,
) -> std::result::Result<Vec<Claim>, FactError> {
    let ids: Vec<&str> = chain.iter().map(|(id, _)| id.as_str()).collect();
    let sql = format!(
        "SELECT {CLAIM_COLUMNS} FROM {claims} AS c WHERE tenant_id = $1 AND version_id = ANY($2)
          ORDER BY seq, id"
    );
    let query = sqlx::query(&sql).bind(tenant).bind(ids);
    let claims = metered::rows(db, query, meter, |row| row_to_claim(row).map(Some)).await?;
    let last: HashMap<&str, Seq> = chain
        .iter()
        .map(|(id, last)| (id.as_str(), *last))
        .collect();
    Ok(metered::narrow(meter, claims, |mut claims| {
        claims.retain(|claim| claim.seq <= last[claim.version_id.as_str()]);
        resolve_slice(claims, q)
    }))
}

/// The rule of `resolve_slice` in SQL. It reads each version from its newest
/// claim backwards until that version has given `limit` facts, so its time does
/// not grow with the lineage unless few facts are in the scope.
///
/// `None` while the database has not checked that every claim can be read. The
/// same statement asks for that, so it holds for the claims that it sees.
async fn part_of_claims(
    db: &mut sqlx::PgConnection,
    tenant: &str,
    claims: &str,
    chain: &[(String, Seq)],
    q: &FactQuery,
    meter: metered::Meter<'_>,
) -> std::result::Result<Option<Vec<Claim>>, FactError> {
    let statuses: Vec<&str> = match q.statuses.as_slice() {
        [] => vec![status_str(ClaimStatus::Accepted)],
        given => given.iter().map(|s| status_str(*s)).collect(),
    };
    let ids: Vec<&str> = chain.iter().map(|(id, _)| id.as_str()).collect();
    let pin = q.as_of_seq.unwrap_or(Seq::MAX);
    let last: Vec<Option<i64>> = chain.iter().map(|c| pg_pin(Some(c.1.min(pin)))).collect();
    let sql = format!(
        "SELECT checked.ready, {CLAIM_COLUMNS} FROM (
             SELECT EXISTS (SELECT FROM pg_constraint
                             WHERE conrelid = 'claims'::regclass
                               AND conname = 'claims_readable_1' AND convalidated
                               AND pg_get_constraintdef(oid) = $7) AS ready
             ) AS checked
           {TABLE_FIRST}
           LEFT JOIN LATERAL (
             SELECT c.* FROM unnest($2::text[], $3::bigint[]) AS v(id, last)
              CROSS JOIN LATERAL (
                 SELECT {CLAIM_COLUMNS} FROM {claims} AS c
                  WHERE c.tenant_id = $1 AND c.version_id = v.id AND c.seq <= v.last
                    AND c.status = ANY($4)
                    AND ($5::text IS NULL OR c.scope_path = $5
                         OR starts_with(c.scope_path, $5 || '.'))
                    AND NOT EXISTS (
                        SELECT FROM {claims} AS s
                         WHERE s.tenant_id = $1 AND s.supersedes_id = c.id
                           AND s.seq <= ($3)[array_position($2, s.version_id)])
                  ORDER BY c.seq DESC LIMIT $6) c
              WHERE checked.ready
              ORDER BY c.seq DESC, c.id DESC LIMIT $6) c ON true
          ORDER BY c.seq, c.id"
    );
    let query = sqlx::query(&sql)
        .bind(tenant)
        .bind(ids)
        .bind(last)
        .bind(statuses)
        .bind(&q.scope_prefix)
        .bind(q.limit.map(|n| i64::try_from(n).unwrap_or(i64::MAX)))
        .bind(claim_values::DEFINITION.as_str());
    let mut ready = false;
    let claims = metered::rows(db, query, meter, |row| {
        ready = row.get("ready");
        // One row without a claim stands for no fact.
        match row.get::<Option<&str>, _>("id") {
            Some(_) => row_to_claim(row).map(Some),
            None => Ok(None),
        }
    })
    .await?;
    Ok(ready.then_some(claims))
}

/// The locked anchors of a checked chain, or those of `keys`, in one
/// statement. Ordered root to leaf and then by seq, so that the later version
/// wins by overwriting.
pub(crate) async fn locked_anchors(
    db: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    chain: &[String],
    pin: Option<Seq>,
    keys: Option<&[&String]>,
    meter: metered::Meter<'_>,
) -> Result<BTreeMap<String, Anchor>> {
    let query = match keys {
        None => sqlx::query(
            "SELECT * FROM anchors
              WHERE tenant_id = $1 AND version_id = ANY($2) AND status = 'locked'
                AND ($3::bigint IS NULL OR seq <= $3)
              ORDER BY array_position($2, version_id), seq",
        ),
        Some(_) => sqlx::query(
            "SELECT a.* FROM unnest($2::text[]) AS v(id) CROSS JOIN unnest($4::text[]) AS w(name)
              CROSS JOIN LATERAL (
                 SELECT * FROM anchors a
                  WHERE a.tenant_id = $1 AND a.version_id = v.id AND a.status = 'locked'
                    AND hashtextextended(a.detail_key, 0) = hashtextextended(w.name, 0)
                    AND a.detail_key = w.name AND ($3::bigint IS NULL OR a.seq <= $3)
                  ORDER BY a.seq DESC LIMIT 1) a
              ORDER BY array_position($2, a.version_id), a.seq",
        ),
    };
    let mut query = query.bind(tenant).bind(chain).bind(pg_pin(pin));
    if let Some(keys) = keys {
        query = query.bind(keys);
    }
    let anchors = metered::rows(db, query, meter, |r| {
        Ok(Some(Anchor {
            id: r.get("id"),
            version_id: r.get("version_id"),
            detail_key: r.get("detail_key"),
            locked_value: r.get("locked_value"),
            locked_at_scope: r.get("locked_at_scope"),
            status: AnchorStatus::Locked,
            seq: unsigned_bigint(r.get("seq"), "seq")?,
            evidence: r.get("evidence"),
        }))
    })
    .await?;
    let mut out = BTreeMap::new();
    for anchor in anchors {
        if let Some(older) = out.insert(anchor.detail_key.clone(), anchor) {
            metered::dropped(meter, older);
        }
    }
    Ok(out)
}

/// What `row_to_claim` reads from the table `c`. Use this and never `*`: the table
/// gets a column while Servers run, and PostgreSQL then refuses a statement that
/// was prepared with `*`.
const CLAIM_COLUMNS: &str =
    "c.id, c.version_id, c.seq, c.claim_type, c.subject, c.key, c.value, c.scope_path, c.status, \
     c.provenance, c.supersedes_id, c.entity_id, c.evidence, c.confidence, c.shape_ref, c.origin";

/// The values that this accepts are those of `claim_values`. Read there what
/// another value needs.
fn row_to_claim(row: &sqlx::postgres::PgRow) -> Result<Claim> {
    let text = |column: &str| row.get::<&str, _>(column);
    let claim_type = known(&CLAIM_TYPES, "claim_type", text("claim_type"))?;
    let status = known(&STATUSES, "status", text("status"))?;
    let provenance = known(&PROVENANCES, "provenance", text("provenance"))?;
    Ok(Claim {
        id: row.get("id"),
        version_id: row.get("version_id"),
        seq: unsigned_bigint(row.get("seq"), "seq")?,
        claim_type,
        subject: row.get("subject"),
        key: row.get("key"),
        value: row.get("value"),
        scope_path: row.get("scope_path"),
        status,
        provenance,
        supersedes_id: row.get("supersedes_id"),
        entity_id: row.get("entity_id"),
        evidence: row
            .try_get::<Option<sqlx::types::Json<munarium_core::json::LiteralValue>>, _>("evidence")
            .map_err(storage_err)?
            .map(|v| v.0 .0),
        confidence: row.get("confidence"),
        shape_ref: row.get("shape_ref"),
        // A JSONB that does not decode is a corrupt row, not an absent
        // origin; surfacing it as None would silently lose provenance.
        origin: match row.get::<Option<serde_json::Value>, _>("origin") {
            None => None,
            Some(v) => Some(
                serde_json::from_value(v)
                    .map_err(|e| storage_err(sqlx::Error::Decode(Box::new(e))))?,
            ),
        },
    })
}

fn claim_type_str(t: ClaimType) -> &'static str {
    match t {
        ClaimType::Fact => "fact",
        ClaimType::Update => "update",
        ClaimType::Correction => "correction",
    }
}

fn status_str(s: ClaimStatus) -> &'static str {
    match s {
        ClaimStatus::Accepted => "accepted",
        ClaimStatus::Disputed => "disputed",
    }
}

fn provenance_str(p: Provenance) -> &'static str {
    match p {
        Provenance::Witnessed => "witnessed",
        Provenance::Backfilled => "backfilled",
        Provenance::Repaired => "repaired",
        Provenance::Emergent => "emergent",
        Provenance::CoverageRepair => "coverage_repair",
    }
}

#[async_trait]
impl StorageBackend for PgStore {
    async fn create_version(
        &self,
        parent_id: Option<&str>,
        metadata: Option<serde_json::Value>,
    ) -> Result<String> {
        let id = format!("memv-{}", uuid::Uuid::new_v4().simple());
        let assess = metadata
            .as_ref()
            .is_some_and(|m| m.get("governance_transition").is_some());
        let (mut tx, root, parent_metadata, parent_snapshot) = if let Some(p) = parent_id {
            let Locked {
                mut tx,
                claims,
                chain,
                root,
                head,
                ..
            } = self.locked_head(p).await?;
            let row = sqlx::query(
                "SELECT metadata FROM memory_versions WHERE tenant_id = $1 AND id = $2",
            )
            .bind(&self.tenant_id)
            .bind(p)
            .fetch_one(&mut *tx)
            .await
            .map_err(storage_err)?;
            let meta: Option<sqlx::types::Json<munarium_core::json::LiteralValue>> =
                row.get("metadata");
            let (facts, anchors) = if assess {
                let rows = sqlx::query(&format!(
                    "SELECT {CLAIM_COLUMNS} FROM {claims} AS c
                      WHERE tenant_id = $1 AND version_id = ANY($2)"
                ))
                .bind(&self.tenant_id)
                .bind(&chain)
                .fetch_all(&mut *tx)
                .await
                .map_err(storage_err)?;
                let facts = resolve_slice(
                    rows.iter().map(row_to_claim).collect::<Result<Vec<_>>>()?,
                    &FactQuery::default(),
                );
                let rows = sqlx::query("SELECT * FROM anchors WHERE tenant_id = $1 AND version_id = ANY($2) AND status = 'locked' ORDER BY array_position($2, version_id), seq")
                .bind(&self.tenant_id).bind(&chain).fetch_all(&mut *tx).await.map_err(storage_err)?;
                let mut anchors = BTreeMap::new();
                for r in rows {
                    let a = Anchor {
                        id: r.get("id"),
                        version_id: r.get("version_id"),
                        detail_key: r.get("detail_key"),
                        locked_value: r.get("locked_value"),
                        locked_at_scope: r.get("locked_at_scope"),
                        status: AnchorStatus::Locked,
                        seq: unsigned_bigint(r.get("seq"), "seq")?,
                        evidence: r.get("evidence"),
                    };
                    anchors.insert(a.detail_key.clone(), a);
                }
                (facts, anchors)
            } else {
                (Vec::new(), BTreeMap::new())
            };
            (
                tx,
                root,
                meta.map(|m| m.0 .0),
                Some(MeshSnapshot {
                    version_id: p.into(),
                    as_of_seq: Some(head),
                    facts,
                    anchors,
                    ..Default::default()
                }),
            )
        } else {
            (
                self.pool.begin().await.map_err(storage_err)?,
                id.clone(),
                None,
                None,
            )
        };
        let metadata = munarium_core::governance::prepare_version_metadata(
            metadata,
            parent_metadata.as_ref(),
            parent_snapshot.as_ref(),
        )?;
        sqlx::query("SELECT set_config('munarium.governance_writer', '1', true)")
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        // `ON CONFLICT DO NOTHING` on ANY constraint, not only the id: an id
        // can equal the unique slug of another tenant.
        sqlx::query(
            "WITH tenant AS (
                 INSERT INTO tenants (id, slug) VALUES ($1, $1) ON CONFLICT DO NOTHING)
             INSERT INTO memory_versions (tenant_id, id, parent_id, lineage_root_id, metadata)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&self.tenant_id)
        .bind(&id)
        .bind(parent_id)
        .bind(&root)
        .bind(&metadata)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        // Once the table is divided, a new root has no claim in bucket 0.
        sqlx::query(
            "INSERT INTO lineage_heads (tenant_id, lineage_root_id, in_bucket_0)
             SELECT $1, $2, relkind <> 'p' FROM pg_class WHERE oid = 'claims'::regclass
             ON CONFLICT DO NOTHING",
        )
        .bind(&self.tenant_id)
        .bind(&root)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        if let Some(finding) = munarium_core::governance::policy_finding(&id, metadata.as_ref()) {
            self.findings_tx(
                &mut tx,
                &id,
                parent_snapshot
                    .as_ref()
                    .and_then(|s| s.as_of_seq)
                    .unwrap_or(0),
                &[finding],
            )
            .await?;
        }
        audit_split::receipts::record(&mut tx, &self.tenant_id, &id, "version")
            .await
            .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(id)
    }

    async fn lineage(&self, version_id: &str) -> Result<Vec<String>> {
        Ok(self
            .lineage_chain(version_id)
            .await?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    }

    async fn head(&self, version_id: &str) -> Result<Seq> {
        let claims = self.place(version_id).await?.source();
        let (_, head) =
            snapshot::chain_and_head(&self.pool, &self.tenant_id, &claims, version_id).await?;
        Ok(head)
    }

    async fn append_claim(
        &self,
        version_id: &str,
        claim: NewClaim,
        expected_head: Option<Seq>,
    ) -> Result<Claim> {
        let mut stored = self
            .append_claims(version_id, vec![claim], expected_head)
            .await?;
        stored
            .pop()
            .ok_or_else(|| KernelError::Storage("append_claims returned no claim for one".into()))
    }

    async fn append_claims(
        &self,
        version_id: &str,
        claims: Vec<NewClaim>,
        expected_head: Option<Seq>,
    ) -> Result<Vec<Claim>> {
        if claims.is_empty() {
            return Ok(Vec::new());
        }
        let (mut tx, out) = self
            .append_claims_uncommitted(version_id, claims, expected_head)
            .await?;
        #[cfg(test)]
        crash_recovery::barrier("before_commit");
        if let Some(first) = out.first() {
            audit_split::receipts::record(&mut tx, &self.tenant_id, &first.id, "claims")
                .await
                .map_err(storage_err)?;
        }
        tx.commit().await.map_err(storage_err)?;
        #[cfg(test)]
        crash_recovery::barrier("after_commit");
        Ok(out)
    }

    async fn append_evaluated_claims(
        &self,
        version_id: &str,
        claims: Vec<NewClaim>,
        expected_head: Seq,
        findings: &[GateFinding],
    ) -> Result<Vec<Claim>> {
        let (mut tx, out) = self
            .append_in_one_call(version_id, claims, Some(expected_head), Some(findings))
            .await?;
        if let Some(first) = out.first() {
            audit_split::receipts::record(&mut tx, &self.tenant_id, &first.id, "claims")
                .await
                .map_err(storage_err)?;
        }
        tx.commit().await.map_err(storage_err)?;
        Ok(out)
    }

    async fn slice_facts(&self, version_id: &str, q: &FactQuery) -> Result<Vec<Claim>> {
        let chain = self.lineage(version_id).await?;
        let claims = self.place(version_id).await?.source();
        let mut db = self.pool.acquire().await.map_err(storage_err)?;
        visible_claims(&mut db, &self.tenant_id, &claims, &chain, q, self.meter()).await
    }

    async fn gate_view(
        &self,
        version_id: &str,
        pin: Seq,
        need: &munarium_core::gates::GateNeed,
    ) -> Result<Option<munarium_core::storage::GateView>> {
        gate_reads::gate_view(self, version_id, pin, need).await
    }

    async fn facts_and_head(&self, version_id: &str, q: &FactQuery) -> Result<(Vec<Claim>, Seq)> {
        snapshot::facts_and_head(self, version_id, q).await
    }

    async fn snapshot(
        &self,
        version_id: &str,
        scope_prefix: Option<&str>,
        fact_limit: Option<usize>,
        as_of_seq: Option<Seq>,
    ) -> Result<MeshSnapshot> {
        snapshot::read(self, version_id, scope_prefix, fact_limit, as_of_seq).await
    }

    async fn get_claim(&self, claim_id: &str) -> Result<Option<Claim>> {
        let claims = self.claims.table_of(claim_id);
        let row = sqlx::query(&format!(
            "SELECT {CLAIM_COLUMNS} FROM {claims} AS c WHERE tenant_id = $1 AND id = $2"
        ))
        .bind(&self.tenant_id)
        .bind(claim_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        let claim = row.as_ref().map(row_to_claim).transpose()?;
        if let Some(c) = &claim {
            self.lineage_chain(&c.version_id).await?;
        }
        Ok(claim)
    }

    async fn superseded_by(&self, claim_id: &str) -> Result<Option<String>> {
        // In every part: a claim of bucket 0 can be replaced by one of another.
        let row = sqlx::query(
            "SELECT id FROM claims WHERE tenant_id = $1 AND supersedes_id = $2
              ORDER BY seq LIMIT 1",
        )
        .bind(&self.tenant_id)
        .bind(claim_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(row.map(|r| r.get("id")))
    }

    async fn lock_anchor(
        &self,
        version_id: &str,
        subject: &str,
        key: &str,
        value: &str,
        scope_path: Option<&str>,
        evidence: Option<serde_json::Value>,
    ) -> Result<Anchor> {
        let Locked { mut tx, last, .. } = self.locked_head(version_id).await?;
        let seq = next_seq(last)?;
        let id = format!("anchor-{}", uuid::Uuid::new_v4().simple());
        let detail_key = format!("{subject}.{key}");
        sqlx::query(
            "INSERT INTO anchors (tenant_id, id, version_id, detail_key, locked_value,
                                  locked_at_scope, status, seq, evidence)
             VALUES ($1, $2, $3, $4, $5, $6, 'locked', $7, $8)",
        )
        .bind(&self.tenant_id)
        .bind(&id)
        .bind(version_id)
        .bind(&detail_key)
        .bind(value)
        .bind(scope_path)
        .bind(seq)
        .bind(&evidence)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        let meta: Option<sqlx::types::Json<munarium_core::json::LiteralValue>> =
            sqlx::query_scalar(
                "SELECT metadata FROM memory_versions WHERE tenant_id = $1 AND id = $2",
            )
            .bind(&self.tenant_id)
            .bind(version_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(storage_err)?;
        let policy = munarium_core::governance::GovernancePolicy::from_stored_metadata(
            meta.as_ref().map(|m| &m.0 .0),
        )?;
        sqlx::query("INSERT INTO ledger_events (tenant_id, version_id, seq, event_type, body) VALUES ($1,$2,$3,'anchor.locked',$4)")
            .bind(&self.tenant_id).bind(version_id).bind(seq).bind(serde_json::json!({"event_schema_version": 2,
                "anchor_id": id, "subject": subject, "key": key, "value": value, "scope_path": scope_path,
                "evidence": evidence, "governance_revision": policy.revision()?, "governance_policy": policy}))
            .execute(&mut *tx).await.map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(Anchor {
            id,
            version_id: version_id.to_string(),
            detail_key,
            locked_value: value.to_string(),
            locked_at_scope: scope_path.map(String::from),
            status: AnchorStatus::Locked,
            seq: unsigned_bigint(seq, "seq")?,
            evidence,
        })
    }

    async fn anchors(
        &self,
        version_id: &str,
        as_of_seq: Option<Seq>,
    ) -> Result<BTreeMap<String, Anchor>> {
        let chain = self.lineage(version_id).await?;
        let (db, tenant) = (&self.pool, &self.tenant_id);
        locked_anchors(db, tenant, &chain, as_of_seq, None, self.meter()).await
    }

    async fn register_promise(
        &self,
        version_id: &str,
        key: &str,
        kind: &str,
        description: &str,
        origin_scope: Option<&str>,
        due_scope: Option<&str>,
    ) -> Result<Promise> {
        let Locked { mut tx, last, .. } = self.locked_head(version_id).await?;
        // Registration advances the ledger clock like every other store, so
        // consecutive registrations stay orderable under a pin.
        let seq = next_seq(last)?;
        let id = format!("prom-{}", uuid::Uuid::new_v4().simple());
        sqlx::query(
            "INSERT INTO promises (tenant_id, id, version_id, key, kind, description,
                                   origin_scope, due_scope, status, seq)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'open', $9)",
        )
        .bind(&self.tenant_id)
        .bind(&id)
        .bind(version_id)
        .bind(key)
        .bind(kind)
        .bind(description)
        .bind(origin_scope)
        .bind(due_scope)
        .bind(seq)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(Promise {
            id,
            version_id: version_id.to_string(),
            key: key.to_string(),
            kind: kind.to_string(),
            description: description.to_string(),
            origin_scope: origin_scope.map(String::from),
            due_scope: due_scope.map(String::from),
            status: PromiseStatus::Open,
            seq: unsigned_bigint(seq, "seq")?,
            fulfilled_seq: None,
        })
    }

    async fn promises(&self, version_id: &str, as_of_seq: Option<Seq>) -> Result<Vec<Promise>> {
        let chain = self.lineage(version_id).await?;
        snapshot::promises(&self.pool, &self.tenant_id, &chain, as_of_seq, self.meter()).await
    }

    async fn fulfill_promise(&self, version_id: &str, key: &str) -> Result<bool> {
        let Locked {
            mut tx,
            chain,
            last,
            ..
        } = self.locked_head(version_id).await?;
        let updated = sqlx::query(
            "UPDATE promises SET status = 'fulfilled', fulfilled_seq = $4
              WHERE tenant_id = $1 AND key = $2 AND status = 'open' AND version_id = ANY($3)
                AND id = (SELECT id FROM promises
                           WHERE tenant_id = $1 AND key = $2 AND status = 'open'
                             AND version_id = ANY($3)
                           ORDER BY seq LIMIT 1)",
        )
        .bind(&self.tenant_id)
        .bind(key)
        .bind(&chain)
        // Fulfillment is a ledger event with its own number: a pin taken at
        // the current head must still read the promise as open.
        .bind(next_seq(last)?)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(updated.rows_affected() > 0)
    }

    async fn record_counts(
        &self,
        version_id: &str,
        key: &str,
        scope_path: &str,
        count: u64,
        budget: Option<u64>,
    ) -> Result<()> {
        let count = pg_bigint(count, "count")?;
        let budget = budget.map(|value| pg_bigint(value, "budget")).transpose()?;
        let Locked { mut tx, last, .. } = self.locked_head(version_id).await?;
        // The upsert re-stamps seq: an updated count is a new observation at
        // the current head. Keeping the original stamp leaked future values
        // into pinned reads (a pin predating the update saw the new count).
        sqlx::query(
            "INSERT INTO mesh_counters (tenant_id, version_id, key, scope_path, count, budget, seq)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (tenant_id, version_id, key, scope_path)
             DO UPDATE SET count = EXCLUDED.count,
                           budget = COALESCE(EXCLUDED.budget, mesh_counters.budget),
                           seq = EXCLUDED.seq",
        )
        .bind(&self.tenant_id)
        .bind(version_id)
        .bind(key)
        .bind(scope_path)
        .bind(count)
        .bind(budget)
        .bind(next_seq(last)?)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(())
    }

    async fn counter_totals(
        &self,
        version_id: &str,
        as_of_seq: Option<Seq>,
    ) -> Result<Vec<CounterTotal>> {
        let chain = self.lineage(version_id).await?;
        snapshot::counter_totals(&self.pool, &self.tenant_id, &chain, as_of_seq, self.meter()).await
    }

    async fn upsert_digest(&self, digest: &Digest) -> Result<()> {
        let built_from_seq = pg_bigint(digest.built_from_seq, "built_from_seq")?;
        sqlx::query(
            "INSERT INTO digests (tenant_id, version_id, tier, scope_path, content,
                                  content_hash, built_from_seq)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (tenant_id, version_id, tier, scope_path)
             DO UPDATE SET content = EXCLUDED.content,
                           content_hash = EXCLUDED.content_hash,
                           built_from_seq = EXCLUDED.built_from_seq",
        )
        .bind(&self.tenant_id)
        .bind(&digest.version_id)
        .bind(digest.tier as i16)
        .bind(&digest.scope_path)
        .bind(&digest.content)
        .bind(&digest.content_hash)
        .bind(built_from_seq)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn digests(&self, version_id: &str) -> Result<Vec<Digest>> {
        let chain = self.lineage(version_id).await?;
        snapshot::digests(&self.pool, &self.tenant_id, &chain, self.meter()).await
    }

    async fn version_metadata(&self, version_id: &str) -> Result<Option<serde_json::Value>> {
        let row: Option<(Option<sqlx::types::Json<munarium_core::json::LiteralValue>>,)> =
            sqlx::query_as("SELECT metadata FROM memory_versions WHERE tenant_id = $1 AND id = $2")
                .bind(&self.tenant_id)
                .bind(version_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(storage_err)?;
        match row {
            Some((meta,)) => Ok(meta.map(|v| v.0 .0)),
            None => Err(KernelError::NotFound {
                kind: "version",
                id: version_id.to_string(),
            }),
        }
    }

    async fn record_findings(
        &self,
        version_id: &str,
        seq: Seq,
        findings: &[munarium_core::types::GateFinding],
    ) -> Result<()> {
        let seq = pg_bigint(seq, "seq")?;
        // One transaction, and the version checked first — the memory store
        // does both. Without the transaction a failure at finding k left
        // 1..k-1 persisted behind an error, and the caller's retry double-
        // filed them (`gate_findings` has no uniqueness). Without the check,
        // findings against an unknown version were accepted and then
        // unreachable, since `findings()` walks the lineage that does not
        // exist.
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        let exists: Option<(String,)> =
            sqlx::query_as("SELECT id FROM memory_versions WHERE tenant_id = $1 AND id = $2")
                .bind(&self.tenant_id)
                .bind(version_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(storage_err)?;
        if exists.is_none() {
            return Err(KernelError::NotFound {
                kind: "version",
                id: version_id.to_string(),
            });
        }
        for f in findings {
            sqlx::query(
                "INSERT INTO gate_findings
                   (tenant_id, version_id, seq, rule_id, severity, message, scope_path, detail)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(&self.tenant_id)
            .bind(version_id)
            .bind(seq)
            .bind(&f.rule_id)
            .bind(severity_text(f.severity))
            .bind(&f.message)
            .bind(&f.scope_path)
            .bind(&f.detail)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        }
        tx.commit().await.map_err(storage_err)
    }

    async fn findings(
        &self,
        version_id: &str,
        q: &munarium_core::storage::FindingsQuery,
    ) -> Result<Vec<munarium_core::storage::StoredFinding>> {
        let limit = pg_bigint(q.limit.unwrap_or(1000), "limit")?;
        let chain = self.lineage(version_id).await?;
        let query = sqlx::query(
            "SELECT seq, rule_id, severity, message, scope_path, detail
               FROM gate_findings
              WHERE tenant_id = $1 AND version_id = ANY($2)
                AND ($3::bigint IS NULL OR seq <= $3)
                AND ($4::text IS NULL OR severity = $4)
                AND ($5::text IS NULL OR rule_id = $5)
                AND ($6::text IS NULL OR rule_id LIKE $6 || '%')
              ORDER BY seq, rule_id
              LIMIT $7",
        )
        .bind(&self.tenant_id)
        .bind(&chain)
        .bind(pg_pin(q.as_of_seq))
        .bind(q.severity.map(severity_text))
        .bind(&q.rule_id)
        .bind(q.rule_prefix.as_deref().map(escape_like))
        .bind(limit);
        let findings = metered::rows(&self.pool, query, self.meter(), |r| {
            Ok(Some(munarium_core::storage::StoredFinding {
                seq: unsigned_bigint(r.get("seq"), "seq")?,
                finding: munarium_core::types::GateFinding {
                    rule_id: r.get("rule_id"),
                    severity: severity_from_text(&r.get::<String, _>("severity")),
                    message: r.get("message"),
                    scope_path: r.get("scope_path"),
                    detail: r.get("detail"),
                },
            }))
        });
        Ok(findings.await?)
    }
}

/// A prefix for `LIKE` with its metacharacters escaped, so a rule id
/// containing `_` matches itself and not any single character.
fn escape_like(prefix: &str) -> String {
    prefix
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub(crate) fn severity_text(s: munarium_core::types::Severity) -> &'static str {
    match s {
        munarium_core::types::Severity::Info => "info",
        munarium_core::types::Severity::Warn => "warn",
        munarium_core::types::Severity::Block => "block",
    }
}

/// Fail closed on vocabulary drift: an unknown stored severity reads as
/// `block` (the strictest), never silently as info.
fn severity_from_text(s: &str) -> munarium_core::types::Severity {
    match s {
        "info" => munarium_core::types::Severity::Info,
        "warn" => munarium_core::types::Severity::Warn,
        _ => munarium_core::types::Severity::Block,
    }
}

// build.rs tracks the migrations directory for the embedded sqlx migrator.

#[cfg(test)]
mod connect_error_tests {
    use super::*;

    #[tokio::test]
    async fn malformed_connection_urls_omit_supplied_text() {
        const CRED: &str = "fictional-db-credential";
        const OPT: &str = "fictional-bad-option";
        for url in [
            format!("postgres://user:{CRED}@127.0.0.1:1/fixture?sslmode={OPT}"),
            format!("postgres://user:{CRED}@127.0.0.1:{OPT}/fixture"),
            format!("missing-scheme/{CRED}/{OPT}"),
        ] {
            let err = match PgStore::connect_with_pool_size(&url, DEFAULT_TENANT, 2).await {
                Ok(_) => panic!("malformed connection URL must be rejected"),
                Err(err) => err,
            };
            let message = err.to_string();
            assert!(
                matches!(err, KernelError::Storage(_)),
                "expected storage error for malformed connection URL"
            );
            assert!(
                message.contains("PostgreSQL") && message.contains("configuration"),
                "expected PostgreSQL configuration category"
            );
            assert!(
                !message.contains(CRED) && !message.contains(OPT),
                "connection error must omit supplied URL values"
            );
        }
    }

    #[test]
    fn connect_err_uses_fixed_categories_without_driver_text() {
        const MARKER: &str = "fictional-driver-detail";
        let cases = [
            (
                sqlx::Error::Configuration(MARKER.into()),
                "invalid PostgreSQL connection configuration",
            ),
            (
                sqlx::Error::PoolTimedOut,
                "PostgreSQL connection pool timed out",
            ),
            (
                sqlx::Error::Tls(MARKER.into()),
                "PostgreSQL TLS connection failed",
            ),
            (
                sqlx::Error::Io(std::io::Error::other(MARKER)),
                "PostgreSQL connection I/O failed",
            ),
            (
                sqlx::Error::Protocol(MARKER.into()),
                "PostgreSQL connection failed",
            ),
        ];
        for (input, expected) in cases {
            let err = connect_err(input);
            let message = err.to_string();
            assert!(
                matches!(err, KernelError::Storage(_)),
                "expected storage error from connect_err"
            );
            assert!(
                message.contains(expected),
                "connection error did not match expected fixed category"
            );
            assert!(
                !message.contains(MARKER),
                "connection error must omit driver detail"
            );
        }
    }
}

#[cfg(test)]
mod new_tenant_tests {
    use super::*;
    use std::sync::Arc;

    fn database() -> Option<String> {
        let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").ok();
        if url.is_none() {
            eprintln!("UNAVAILABLE: requires a disposable MUNARIUM_TEST_DATABASE_URL");
        }
        url
    }

    #[tokio::test]
    async fn new_tenants_open_from_several_connections_at_once() {
        let Some(url) = database() else { return };
        PgStore::connect(&url, DEFAULT_TENANT).await.unwrap();
        // Connected before the rounds, so that the opens of a round reach
        // PostgreSQL at the same moment.
        let mut pools = Vec::new();
        for _ in 0..8 {
            let options = session::pool_options().max_connections(1);
            pools.push(options.connect(&url).await.unwrap());
        }
        for _ in 0..200 {
            let tenant = format!("new-{}", uuid::Uuid::new_v4());
            let start = Arc::new(tokio::sync::Barrier::new(pools.len()));
            let mut opens = tokio::task::JoinSet::new();
            for pool in &pools {
                let (pool, tenant, start) = (pool.clone(), tenant.clone(), start.clone());
                opens.spawn(async move {
                    start.wait().await;
                    PgStore::open(pool, &tenant).await.map(drop)
                });
            }
            while let Some(opened) = opens.join_next().await {
                opened.unwrap().unwrap();
            }
        }
    }

    #[tokio::test]
    async fn an_id_that_is_the_slug_of_another_tenant_fails_the_start() {
        let Some(url) = database() else { return };
        // The first migration adds `tenant-default` with the slug `default`.
        PgStore::connect(&url, DEFAULT_TENANT).await.unwrap();
        let Err(error) = PgStore::connect(&url, "default").await else {
            panic!("a tenant without a row of its own must not open");
        };
        assert!(error.to_string().contains("tenants_slug_key"), "{error}");
    }
}
