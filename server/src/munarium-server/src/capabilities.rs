// SPDX-License-Identifier: Apache-2.0
//! Tenant-scoped observations. No discovery, upstream requests or business writes.
use crate::postgres_only::{self, PostgresFeature};
use crate::{error::ApiError, state::AppState};
use axum::{extract::State, http::HeaderMap, response::IntoResponse, Json};
use chrono::{DateTime, Utc};
use munarium_core::KernelError;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub(crate) struct CapabilityReport {
    report_version: u32,
    catalogue_version: u32,
    tenant_id: String,
    observed_at: DateTime<Utc>,
    coverage: Coverage,
    component_versions: ComponentVersions,
    configuration_revision: String,
    installation_id: Uuid,
    /// Current only when independently confirmed. Null otherwise.
    #[schema(required = true)]
    recovery_epoch: Option<i64>,
    continuity: Continuity,
    capabilities: Vec<CapabilityObservation>,
    /// Features that need PostgreSQL, and what this replica does with them.
    postgres_features: Vec<PostgresFeature>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ComponentVersions {
    server: &'static str,
    /// The wire version compiled into Server, not an observation of a Matrix service.
    matrix_contract: &'static str,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Coverage {
    AnsweringReplica,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Continuity {
    Current,
    Unknown,
    Ephemeral,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CapabilityObservation {
    id: &'static str,
    version: u32,
    status: CapabilityStatus,
    reason: CapabilityReason,
    observed_at: DateTime<Utc>,
    stale: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CapabilityStatus {
    Enabled,
    Disabled,
    Incompatible,
    Unverified,
    Unavailable,
}

#[derive(Serialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CapabilityReason {
    Serving,
    ConfiguredOn,
    ConfiguredOff,
    PostgresRequired,
    NotChecked,
    VersionMismatch,
    ObservationExpired,
    PartialCoverage,
}

impl CapabilityReason {
    fn status(self) -> CapabilityStatus {
        use CapabilityStatus::*;
        match self {
            Self::Serving | Self::ConfiguredOn => Enabled,
            Self::ConfiguredOff => Disabled,
            Self::PostgresRequired => Unavailable,
            Self::VersionMismatch => Incompatible,
            Self::NotChecked | Self::ObservationExpired | Self::PartialCoverage => Unverified,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Evidence {
    Report,
    Revocation,
    Mcp,
    AuditExport,
    Matrix,
    PeerVersion,
    Coverage,
    Certified,
    Unchecked,
}

#[derive(Clone, Copy)]
struct Definition {
    id: &'static str,
    version: u32,
    #[cfg_attr(not(test), allow(dead_code))] // Checked against the published catalogue in tests.
    meaning: &'static str,
    evidence: Evidence,
}

const CATALOGUE_VERSION: u32 = 4;
const CATALOGUE: &[Definition] = &[
    Definition {
        id: "server.report.1",
        version: 1,
        meaning: "This replica serves the capability report.",
        evidence: Evidence::Report,
    },
    Definition {
        id: "server.token.revocation.1",
        version: 1,
        meaning: "This replica consults recorded revocations for capability token IDs. Requires PostgreSQL.",
        evidence: Evidence::Revocation,
    },
    Definition {
        id: "server.mcp.1",
        version: 1,
        meaning: "This replica enables the MCP endpoint. Individual tools require their own grants.",
        evidence: Evidence::Mcp,
    },
    Definition {
        id: "matrix.contract.1",
        version: 1,
        meaning: "The configured Matrix service matches the compiled wire contract. A configured URL alone cannot verify a match.",
        evidence: Evidence::Matrix,
    },
    Definition {
        id: "server.peer.version.1",
        version: 1,
        meaning: "Live heartbeats in this environment agree with this build version. A difference rules out exact agreement.",
        evidence: Evidence::PeerVersion,
    },
    Definition {
        id: "server.replica.coverage.1",
        version: 1,
        meaning: "Every serving replica has been checked.",
        evidence: Evidence::Coverage,
    },
    Definition {
        id: "server.active.checks.1",
        version: 1,
        meaning: "Active checks have verified the configured services.",
        evidence: Evidence::Unchecked,
    },
    Definition {
        id: "server.target.comparison.1",
        version: 1,
        meaning: "This installation meets the requirements of a target release.",
        evidence: Evidence::Unchecked,
    },
    Definition {
        id: "server.audit.export.1",
        version: 1,
        meaning: "This replica is configured to export audit metadata. Delivery is checked separately.",
        evidence: Evidence::AuditExport,
    },
    Definition {
        id: "server.review.1",
        version: 1,
        meaning: "This replica serves the review queue. Review rights and current subject access are required.",
        evidence: Evidence::Report,
    },
    Definition {
        id: "server.certified.answers.1",
        version: 1,
        meaning: "This replica supports certified answers in PostgreSQL. Each collection requires explicit opt-in.",
        evidence: Evidence::Certified,
    },
];

const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub(crate) struct OmitReportBody;

#[derive(Default, sqlx::FromRow)]
struct Heartbeats {
    different: Option<DateTime<Utc>>,
    live: Option<DateTime<Utc>>,
    expired: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct Snapshot {
    installation_id: Uuid,
    recovery_epoch: i64,
    #[sqlx(flatten)]
    heartbeats: Heartbeats,
}

impl Snapshot {
    fn continuity(
        &self,
        witness: Option<crate::recovery_epoch::Witness>,
    ) -> (Option<i64>, Continuity) {
        if witness == Some((self.installation_id, self.recovery_epoch)) {
            (Some(self.recovery_epoch), Continuity::Current)
        } else {
            (None, Continuity::Unknown)
        }
    }
}

// A single snapshot of the singleton and a bounded result for this deployment.
// No identities, addresses or peer configuration leave PostgreSQL.
async fn snapshot(pool: &sqlx::PgPool, environment: &str) -> Result<Snapshot, KernelError> {
    let read = sqlx::query_as(
        "SELECT installation_id, recovery_epoch, different, live, expired
         FROM server_installation CROSS JOIN (
            SELECT max(last_seen_at) FILTER (WHERE expires_at > now() AND version <> $2) AS different,
                   max(last_seen_at) FILTER (WHERE expires_at > now()) AS live,
                   max(last_seen_at) FILTER (WHERE expires_at <= now()) AS expired
            FROM server_replica_heartbeats WHERE environment_id = $1
         ) observed")
        .bind(environment).bind(SERVER_VERSION).fetch_one(pool);
    tokio::time::timeout(crate::replica_fleet::READ_TIMEOUT, read)
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| KernelError::Storage("installation observation unavailable".into()))
}

struct Facts {
    postgres: bool,
    revocation: bool,
    mcp: bool,
    audit_export: bool,
    matrix: bool,
    heartbeats: Heartbeats,
}

impl Facts {
    fn revision(&self) -> String {
        // An allowlist of *public* capability inputs. Never serialize Config
        // or hash the registry, token material, addresses or provider settings.
        let flags = [
            self.postgres,
            self.revocation,
            self.mcp,
            self.matrix,
            self.audit_export,
        ]
        .map(u8::from);
        format!("{:x}", Sha256::digest(flags))
    }

    fn observation(&self, definition: &Definition, now: DateTime<Utc>) -> CapabilityObservation {
        use CapabilityReason::*;
        use Evidence::*;
        let mut at = now;
        let reason = match definition.evidence {
            Certified if !self.postgres => PostgresRequired,
            Report | Certified => Serving,
            Revocation if !self.revocation => ConfiguredOff,
            Revocation if !self.postgres => PostgresRequired,
            Revocation => ConfiguredOn,
            Mcp if self.mcp => ConfiguredOn,
            Mcp => ConfiguredOff,
            AuditExport if self.audit_export => ConfiguredOn,
            AuditExport => ConfiguredOff,
            Matrix if !self.matrix => ConfiguredOff,
            Matrix | Unchecked => NotChecked,
            Coverage => PartialCoverage,
            PeerVersion => {
                if let Some(time) = self.heartbeats.different {
                    at = time;
                    VersionMismatch
                } else if let Some(time) = self.heartbeats.live {
                    at = time;
                    PartialCoverage
                } else if let Some(time) = self.heartbeats.expired {
                    at = time;
                    ObservationExpired
                } else {
                    NotChecked
                }
            }
        };
        CapabilityObservation {
            id: definition.id,
            version: definition.version,
            status: reason.status(),
            observed_at: at,
            stale: matches!(reason, ObservationExpired),
            reason,
        }
    }
}

async fn observe(state: &AppState, tenant_id: String) -> Result<CapabilityReport, KernelError> {
    use crate::recovery_epoch::Installation;
    let (installation_id, recovery_epoch, continuity, heartbeats) = match &state.installation {
        Installation::Memory(id) => (*id, None, Continuity::Ephemeral, Heartbeats::default()),
        Installation::Postgres(witness) => {
            let pool = state
                .pg_pool()
                .ok_or_else(|| KernelError::Storage("missing installation store".into()))?;
            let row = snapshot(pool, &state.fleet.environment()).await?;
            let (epoch, continuity) = row.continuity(*witness);
            (row.installation_id, epoch, continuity, row.heartbeats)
        }
    };
    let facts = Facts {
        postgres: state.pg_pool().is_some(),
        revocation: state.config.token_revocation_check,
        mcp: state.mcp.settings.enabled,
        audit_export: state.metrics.export.enabled(),
        matrix: state.config.matrix_base_url.is_some(),
        heartbeats,
    };
    let observed_at = Utc::now();
    Ok(CapabilityReport {
        report_version: 1,
        catalogue_version: CATALOGUE_VERSION,
        tenant_id,
        observed_at,
        coverage: Coverage::AnsweringReplica,
        component_versions: ComponentVersions {
            server: SERVER_VERSION,
            matrix_contract: munarium_core::matrix_pin::CONTRACT_VERSION,
        },
        configuration_revision: facts.revision(),
        installation_id,
        recovery_epoch,
        continuity,
        capabilities: CATALOGUE
            .iter()
            .map(|d| facts.observation(d, observed_at))
            .collect(),
        postgres_features: postgres_only::report(facts.postgres),
    })
}

/// Return this replica's observations for the caller's tenant.
/// Requires the explicit capabilities_read scope. No external checks run.
#[utoipa::path(get, path = "/v1/capabilities", tag = "capabilities",
    responses(
        (status = 200, body = CapabilityReport, description = "Versioned, tenant-scoped observations"),
        (status = 401, description = "Missing or invalid bearer"),
        (status = 403, description = "Missing capabilities_read scope or refused principal")
    )
)]
pub(crate) async fn get_capabilities(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
) -> Result<axum::response::Response, ApiError> {
    let uid = crate::middleware::uid_or_anonymous(uid.as_ref());
    let access = crate::rest::data_plane_access(
        &state,
        &headers,
        &uid,
        munarium_access::SCOPE_CAPABILITIES_READ,
    )
    .await?;
    let report = observe(&state, access.tenant_id).await?;
    let mut response = (
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(report),
    )
        .into_response();
    // Preserve the usual per-user interaction record without granting
    // readers of that audit log a second way to fetch the report.
    response.extensions_mut().insert(OmitReportBody);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn only_the_same_installation_and_exact_external_epoch_confirm_continuity() {
        let id = Uuid::new_v4();
        let restored = Snapshot {
            installation_id: id,
            recovery_epoch: 5,
            heartbeats: Heartbeats::default(),
        };
        for witness in [
            None,
            Some((id, 6)),
            Some((id, 4)),
            Some((Uuid::new_v4(), 5)),
        ] {
            assert!(matches!(
                restored.continuity(witness),
                (None, Continuity::Unknown)
            ));
        }
        assert!(matches!(
            restored.continuity(Some((id, 5))),
            (Some(5), Continuity::Current)
        ));
    }

    // Append a checkpoint for each new catalogue version. Preserve previous
    // prefixes, including retired definitions. The meaning includes the
    // observation rule as well as the published text.
    const RELEASES: &[(usize, &str)] = &[
        (
            8,
            "2e3031543920aeb8256a077b602c5f0aaee1a7bb37dd9f2ae1fcba49bcbc71a8",
        ),
        (
            9,
            "4a32cd0d50c224177535073c1bcb571cb77487db3999b5b2fc30a0145439ab79",
        ),
        (
            10,
            "5a9883ba38eec4d2daa76b4134657860cde9ddc9109dd3a53f39920fb7921f5e",
        ),
        (
            11,
            "33e84a3fa8ccc4f7c4daaba67c84bda42c353c5e2ed13e70c0f9014ef610da38",
        ),
    ];

    fn preserves_history(entries: &[Definition]) -> bool {
        let mut seen = HashSet::new();
        for entry in entries {
            let Some((stem, version)) = entry.id.rsplit_once('.') else {
                return false;
            };
            if !seen.insert(entry.id)
                || entry.version == 0
                || version != entry.version.to_string()
                || !stem.contains('.')
                || !stem.split('.').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                })
            {
                return false;
            }
        }
        RELEASES.iter().all(|(len, expected)| {
            let Some(history) = entries.get(..*len) else {
                return false;
            };
            let mut hash = Sha256::new();
            for e in history {
                hash.update(format!(
                    "{}|{}|{:?}|{}\n",
                    e.id, e.version, e.evidence, e.meaning
                ));
            }
            format!("{:x}", hash.finalize()) == *expected
        })
    }

    #[test]
    fn catalogue_history_rejects_removal_reuse_and_changed_meaning() {
        assert!(preserves_history(CATALOGUE));
        assert_eq!(RELEASES.len(), CATALOGUE_VERSION as usize);
        assert_eq!(RELEASES.last().unwrap().0, CATALOGUE.len());
        assert!(!preserves_history(&CATALOGUE[1..]));
        let mut changed = CATALOGUE.to_vec();
        changed[0].meaning = "New meaning";
        assert!(!preserves_history(&changed));
        changed[0] = Definition {
            evidence: Evidence::Unchecked,
            ..CATALOGUE[0]
        };
        assert!(!preserves_history(&changed));
        let mut extended = CATALOGUE.to_vec();
        extended.push(CATALOGUE[0]);
        assert!(!preserves_history(&extended));
        *extended.last_mut().unwrap() = Definition {
            id: "server.report.2",
            version: 2,
            ..changed[0]
        };
        assert!(preserves_history(&extended));
    }

    #[test]
    fn catalogue_page_matches_code() {
        let page = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/api/capabilities.md"
        ))
        .unwrap();
        let published: Vec<_> = page
            .lines()
            .skip_while(|line| *line != "| Identifier | Version | Meaning |")
            .skip(2)
            .take_while(|line| line.starts_with('|'))
            .collect();
        let rows: Vec<_> = CATALOGUE
            .iter()
            .map(|d| format!("| `{}` | {} | {} |", d.id, d.version, d.meaning))
            .collect();
        assert_eq!(published, rows);
    }
}
