// SPDX-License-Identifier: Apache-2.0
//! The features that need PostgreSQL, in one list. The errors of their
//! routes, the capability report and its page take their text from here, and
//! a test calls every documented route on the memory store and compares.
//!
//! A feature with a memory store does not belong here. Like the whole memory
//! store, it keeps its records until the process ends.

use crate::state::AppState;
use munarium_core::{KernelError, Result};
use serde::Serialize;
use sqlx::PgPool;
use utoipa::ToSchema;

/// What a caller can expect of a feature on the answering replica.
#[derive(Serialize, ToSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StoreSupport {
    /// PostgreSQL is configured and holds the records of the feature.
    Stored,
    /// The memory store refuses the feature.
    Refused,
    /// The memory store answers, but no record of the call is kept.
    NotRecorded,
    /// The memory store answers and forgets the records when the process ends.
    UntilRestart,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct PostgresFeature {
    id: &'static str,
    description: &'static str,
    support: StoreSupport,
}

pub(crate) struct Feature {
    id: &'static str,
    description: &'static str,
    /// Its behavior on the memory store.
    memory: StoreSupport,
    /// What its routes say there, or why Server does not start with its
    /// setting. Empty if nothing is refused.
    pub(crate) error: &'static str,
    #[cfg_attr(not(test), allow(dead_code))] // Compared with the real answers.
    routes: &'static [&'static str],
}

impl Feature {
    pub(crate) fn missing(&self) -> KernelError {
        KernelError::InvalidInput(self.error.into())
    }

    pub(crate) fn pool<'a>(&self, state: &'a AppState) -> Result<&'a PgPool> {
        state.pg_pool().ok_or_else(|| self.missing())
    }
}

const ENDPOINT: &str = "this endpoint requires the postgres store (MUNARIUM_STORE=postgres)";

/// The error of the features that share one text.
pub(crate) fn missing() -> KernelError {
    KernelError::InvalidInput(ENDPOINT.into())
}

/// The pool, or the error that those features share.
pub(crate) fn pool(state: &AppState) -> Result<&PgPool> {
    state.pg_pool().ok_or_else(missing)
}

const fn refused(
    id: &'static str,
    description: &'static str,
    error: &'static str,
    routes: &'static [&'static str],
) -> Feature {
    Feature {
        id,
        description,
        memory: StoreSupport::Refused,
        error,
        routes,
    }
}

pub(crate) const RETRIEVAL: Feature = refused(
    "retrieval",
    "Collections, sources, indexes, search and answers from them.",
    "retrieval requires the postgres store (MUNARIUM_STORE=postgres)",
    &[
        "GET /v1/collections",
        "POST /v1/collections",
        "GET /v1/collections/{id}",
        "POST /v1/collections/{collection_id}/activate-index",
        "GET /v1/collections/{id}/inference",
        "PUT /v1/collections/{id}/inference",
        "POST /v1/collections/{id}/inference/enroll",
        "POST /v1/collections/{id}/inference/rollback",
        "GET /v1/indexes/{shape_ref}",
        "POST /v1/indexes/{shape_ref}/build",
        "POST /v1/search",
        "PUT /v1/sources",
        "GET /v1/sources/{source_id}",
        "POST /v1.2/answers",
        "POST /v1.2/query",
        "POST /v1.2/search",
        "PUT /v1.2/collections/{id}/certified-answers",
        "GET /v1.2/collections/{id}/governance",
        "PUT /v1.2/collections/{id}/governance",
        "GET /v1.2/collections/{id}/publications/{publication_id}",
        "GET /v1.2/collections/{id}/vocabulary",
        "PUT /v1.2/collections/{id}/vocabulary",
        "PATCH /v1.2/collections/{id}/vocabulary",
        "POST /v1.2/collections/{id}/vocabulary/refresh",
        "GET /v1.2/collections/{id}/vocabulary/revision",
    ],
);

pub(crate) const INFERENCE: Feature = refused(
    "inference",
    "Inference endpoints of a collection, their checks and their report.",
    "inference requires the postgres store",
    &[
        "POST /v1/providers/{name}/inference-probe",
        "GET /v1/providers/{name}/inference-status",
        "GET /v1/reports/inference",
    ],
);

pub(crate) const INDEX_ARTIFACTS: Feature = refused(
    "index_artifacts",
    "The catalog of index files, their checks, bindings and rebuilds.",
    "index artifacts require the postgres store (MUNARIUM_STORE=postgres): the \
     catalog, bindings and attempts are all durable truth",
    &[
        "POST /v1/index-artifacts/backfill",
        "GET /v1/index-artifacts/{index_version_id}",
        "POST /v1/index-artifacts/{index_version_id}/bind",
        "POST /v1/index-artifacts/{index_version_id}/rebuild",
        "POST /v1/index-artifacts/{index_version_id}/verify",
    ],
);

pub(crate) const INDEX_PROMOTION: Feature = refused(
    "index_promotion",
    "Putting a checked index file into service.",
    "promotion requires the postgres store",
    &["POST /v1/index-artifacts/{index_version_id}/promote"],
);

pub(crate) const EVALUATIONS: Feature = refused(
    "evaluations",
    "Evaluation runs from the console and their results.",
    "evaluations need the PostgreSQL store",
    &["GET /v1/evaluations", "GET /v1/evaluations/{id}"],
);

pub(crate) const BUILD_JOBS: Feature = refused(
    "index_build_jobs",
    "The queue of index builds.",
    "build jobs require the postgres store",
    &[
        "GET /v1/index-build-jobs",
        "POST /v1/index-build-jobs",
        "GET /v1/index-build-jobs/{job_id}",
        "POST /v1/index-build-jobs/{job_id}/cancel",
        "GET /v1/index-build-jobs/{job_id}/events",
        "GET /v1/index-build-jobs/{job_id}/progress",
        "GET /v1/index-build-jobs/{job_id}/versions",
    ],
);

pub(crate) const ROLLOUT: Feature = refused(
    "retrieval_rollout",
    "The choice between PostgreSQL search and index files for each scope.",
    "the rollout selector requires the postgres store",
    &[
        "PUT /v1/retrieval-rollout",
        "GET /v1/retrieval-rollout/{scope_kind}/{scope_id}",
    ],
);

pub(crate) const MCP_TOOL_SETS: Feature = refused(
    "mcp_tools",
    "Calls of MCP tools, and named tool sets. Each call needs its audit record.",
    "MCP tool sets store requires PostgreSQL (MUNARIUM_STORE=postgres)",
    &[],
);

pub(crate) const QUOTAS: Feature = refused(
    "quotas",
    "Limits on requests and stored bytes. On the memory store, Server does not start with a quota operator.",
    "quotas require PostgreSQL",
    &[],
);

pub(crate) const AUDIT_EXPORT: Feature = refused(
    "audit_export",
    "Export of audit metadata. On the memory store, Server does not start with an export file.",
    "audit export requires PostgreSQL",
    &[],
);

pub(crate) const APPLICATIONS: Feature = refused(
    "applications",
    "Registered applications, their keys, tokens and grants.",
    "storage error; see the server log for this request id",
    &[
        "POST /v1/applications",
        "POST /v1/application-grants",
        "POST /v1/application-tokens",
    ],
);

/// Every feature that needs PostgreSQL. The capability report lists them in
/// this order.
const FEATURES: &[&Feature] = &[
    &RETRIEVAL,
    &refused(
        "original_documents",
        "Reading the original file of a source.",
        ENDPOINT,
        &["GET /v1.2/collections/{id}/originals/{source_id}/{sha256}"],
    ),
    &refused(
        "ingest",
        "Uploads of documents, single, in batches and in bulk.",
        ENDPOINT,
        &[
            "POST /v1/ingest",
            "POST /v1/ingest/batch",
            "POST /v1/ingest/bulk",
            "POST /v1/ingest/bulk/manifest",
            "GET /v1/ingest/bulk/{bulk_id}",
            "POST /v1/ingest/bulk/{bulk_id}/cancel",
            "POST /v1/ingest/bulk/{bulk_id}/chunk",
            "POST /v1/ingest/bulk/{bulk_id}/complete",
            "GET /v1/ingest/bulk/{bulk_id}/needed",
            "POST /v1/ingest/bulk/{bulk_id}/parts",
            "POST /v1/ingest/bulk/{bulk_id}/seal",
        ],
    ),
    &refused(
        "session_holds",
        "Holds on the turns of sessions.",
        ENDPOINT,
        &["GET /v1/session-holds", "POST /v1/session-holds"],
    ),
    &refused(
        "source_retention",
        "Retention and removal of sources.",
        ENDPOINT,
        &["GET /v1/source-retention", "POST /v1/source-retention"],
    ),
    &refused(
        "vocabulary_settings",
        "Vocabulary settings of a tenant.",
        ENDPOINT,
        &[
            "GET /v1.2/vocabulary-settings",
            "PUT /v1.2/vocabulary-settings",
        ],
    ),
    &refused(
        "certified_answers",
        "Certified answers.",
        ENDPOINT,
        &[
            "GET /v1/certified-answers",
            "POST /v1/certified-answers",
            "GET /v1/certified-answers/{id}",
            "POST /v1/certified-answers/{id}/withdraw",
        ],
    ),
    &INFERENCE,
    &refused(
        "runbooks",
        "Stored runbooks and their runs. Checking a runbook works on both stores.",
        ENDPOINT,
        &[
            "GET /v1/runbooks",
            "POST /v1/runbooks",
            "GET /v1/runbooks/{name}",
            "POST /v1/runbooks/{name}/remove-confirm",
            "POST /v1/runbooks/{name}/remove-request",
            "POST /v1/runbooks/{name}/runs",
            "GET /v1/runs/{run_id}",
            "POST /v1/runs/{run_id}/steps/{ordinal}/approve",
        ],
    ),
    &refused(
        "sessions",
        "Question sessions and their turns.",
        ENDPOINT,
        &[
            "POST /v1/runbooks/{name}/sessions",
            "GET /v1/sessions/{id}",
            "POST /v1/sessions/{id}/close",
            "POST /v1/sessions/{id}/turns",
            "POST /v1/sessions/{id}/turns/stream",
        ],
    ),
    &EVALUATIONS,
    &refused(
        "authoring",
        "Drafts of runbook sets. The pattern catalog works on both stores.",
        ENDPOINT,
        &[
            "GET /v1/authoring/drafts",
            "POST /v1/authoring/drafts",
            "GET /v1/authoring/drafts/{draft_id}",
            "DELETE /v1/authoring/drafts/{draft_id}",
            "PUT /v1/authoring/drafts/{draft_id}/answers",
            "POST /v1/authoring/drafts/{draft_id}/apply",
            "POST /v1/authoring/drafts/{draft_id}/assist",
            "POST /v1/authoring/drafts/{draft_id}/export",
            "POST /v1/authoring/drafts/{draft_id}/validate",
        ],
    ),
    &refused(
        "usage_reports",
        "Reports of usage, cost, audit, evidence, sessions, runbooks and Matrix.",
        ENDPOINT,
        &[
            "GET /v1/reports/audit",
            "GET /v1/reports/cost",
            "GET /v1/reports/endpoints",
            "GET /v1/reports/evidence",
            "GET /v1/reports/matrix",
            "GET /v1/reports/runbooks",
            "GET /v1/reports/sessions",
            "GET /v1/reports/timeseries",
            "GET /v1/reports/usage",
        ],
    ),
    &refused(
        "monetary_budgets",
        "Price lists, recorded costs and their report.",
        ENDPOINT,
        &[
            "GET /v1/monetary/prices",
            "POST /v1/monetary/prices",
            "POST /v1/monetary/observations",
            "GET /v1/reports/money",
        ],
    ),
    &refused(
        "command_recovery",
        "Protection against running a command twice after an interruption.",
        ENDPOINT,
        &[
            "GET /v1/command-recovery",
            "POST /v1/command-recovery",
            "GET /v1/command-recovery/receipt",
        ],
    ),
    &INDEX_ARTIFACTS,
    &INDEX_PROMOTION,
    &BUILD_JOBS,
    &ROLLOUT,
    &MCP_TOOL_SETS,
    &QUOTAS,
    &AUDIT_EXPORT,
    &APPLICATIONS,
    &refused(
        "answer_trace",
        "The stored trace of an answer. Each read needs its audit record.",
        "The audit read could not be recorded.",
        &["GET /v1/audit/sessions/{session_id}/turns/{ordinal}"],
    ),
    &refused(
        "access_token_records",
        "The list of issued capability tokens and their revocation.",
        ENDPOINT,
        &[
            "GET /v1/access-tokens",
            "POST /v1/access-tokens/{jti}/revoke",
        ],
    ),
    &Feature {
        id: "access_token_issue",
        description:
            "Issue of capability tokens. Without a record, a token stays valid until it expires.",
        memory: StoreSupport::NotRecorded,
        error: "",
        routes: &["POST /v1/access-tokens"],
    },
    &Feature {
        id: "interaction_audit",
        description: "The record of each request.",
        memory: StoreSupport::NotRecorded,
        error: "",
        routes: &[],
    },
    &Feature {
        id: "provider_settings",
        description: "Model providers and token limits of a tenant.",
        memory: StoreSupport::UntilRestart,
        error: "",
        routes: &[
            "GET /v1/providers",
            "POST /v1/providers",
            "GET /v1/max-tokens",
            "POST /v1/max-tokens",
        ],
    },
];

/// The list as the capability report shows it.
pub(crate) fn report(postgres: bool) -> Vec<PostgresFeature> {
    FEATURES
        .iter()
        .map(|f| PostgresFeature {
            id: f.id,
            description: f.description,
            support: if postgres {
                StoreSupport::Stored
            } else {
                f.memory
            },
        })
        .collect()
}

#[cfg(test)]
#[path = "postgres_only_tests.rs"]
mod tests;
