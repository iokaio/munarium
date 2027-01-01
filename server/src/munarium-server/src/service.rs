// SPDX-License-Identifier: Apache-2.0
//! The shared command/query service layer. BOTH planes (REST handlers, tonic
//! impls) convert to these calls, so gate behavior, supersession, and pin
//! semantics cannot diverge between planes — the conformance suite asserts it.
//!
//! The command path IS the governance path: ProposeClaim/AppendEvents load
//! the snapshot, run the deterministic gates, and record block-flagged claims
//! as DISPUTED (never dropped).

use munarium_api_conv::{convert, Convert};
use munarium_api_types as dto;
use munarium_core::composer::compose;
use munarium_core::gates::{blocked_claim_keys, run_gates_with_policies};
use munarium_core::ledger::FactQuery;
use munarium_core::storage::{load_snapshot, NewClaim, StorageBackend};
use munarium_core::types::*;
use munarium_core::{KernelError, Result};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct CommandOutcome {
    pub claims: Vec<Claim>,
    pub findings: Vec<GateFinding>,
    pub head_seq: Seq,
}

fn to_new_claim(req: &dto::ProposeClaimRequest, status: ClaimStatus) -> NewClaim {
    NewClaim {
        claim_type: req.claim_type.convert(),
        subject: req.subject.clone(),
        key: req.key.clone(),
        value: req.value.clone(),
        scope_path: req.scope_path.clone(),
        status,
        provenance: req.provenance.map(convert).unwrap_or(Provenance::Witnessed),
        supersedes_id: req.supersedes_id.clone(),
        entity_id: req.entity_id.clone(),
        evidence: req.evidence.clone(),
        confidence: req.confidence,
        shape_ref: req.shape_ref.clone(),
        origin: req.origin.clone().map(convert),
    }
}

/// Shape validation for the command path: a claim bearing `shape_ref` whose
/// body fails the shape's JSON Schema draws a `shape.schema-violation` BLOCK
/// finding — same lifecycle as every gate: blocked, recorded disputed, never
/// dropped.
fn shape_findings(
    shapes: &munarium_shapes::ShapeRegistry,
    tenant: &str,
    claims: &[dto::ProposeClaimRequest],
    scope: Option<&str>,
    revisions: &mut Vec<serde_json::Value>,
) -> Vec<GateFinding> {
    let mut findings = Vec::new();
    for c in claims {
        let Some(shape_ref) = &c.shape_ref else {
            continue;
        };
        let body = munarium_shapes::claim_body(&c.subject, &c.key, &c.value, c.evidence.as_ref());
        let (revision, outcome) = shapes.validate_with_revision(tenant, shape_ref, &body);
        revisions.push(serde_json::json!({"ref": shape_ref, "yaml_hash": revision}));
        if let Err(citation) = outcome {
            findings.push(GateFinding {
                rule_id: "shape.schema-violation".into(),
                severity: Severity::Block,
                message: format!(
                    "claim '{}.{}' violates shape {shape_ref}: {citation}",
                    c.subject, c.key
                ),
                scope_path: scope.map(String::from),
                detail: Some(serde_json::json!({
                    "claim_key": format!("{}.{}", c.subject, c.key),
                    "shape_ref": shape_ref,
                    "policy_citation": citation,
                })),
            });
        }
    }
    findings
}

/// How the gates of this process have read since its start: `keyed`, `whole`,
/// and both with an `equal` or a `different` result.
pub(crate) static GATE_READS: [(&str, AtomicU64); 4] = [
    ("keyed", AtomicU64::new(0)),
    ("whole", AtomicU64::new(0)),
    ("equal", AtomicU64::new(0)),
    ("different", AtomicU64::new(0)),
];

/// What the gates see of the lineage at `pin`. The chronology gate resolves its
/// timeline over all subjects, so a version with such rules reads everything.
async fn gate_snapshot(
    store: &dyn StorageBackend,
    version_id: &str,
    pin: Seq,
    candidate: &Candidate,
    chronology: Option<&munarium_core::chrono_gate::ChronologyRules>,
) -> Result<MeshSnapshot> {
    let view = match chronology {
        Some(_) => None,
        None => {
            let need = munarium_core::gates::GateNeed::of(candidate);
            store.gate_view(version_id, pin, &need).await?
        }
    };
    let read = match view.as_ref().map(|view| view.compared) {
        Some(None) => 0,
        None => 1,
        Some(Some(true)) => 2,
        Some(Some(false)) => 3,
    };
    GATE_READS[read].1.fetch_add(1, Ordering::Relaxed);
    if read == 3 {
        tracing::warn!(
            version = version_id,
            seq = pin,
            "the gates read by key differ from the whole view, which decides"
        );
    }
    match view {
        Some(view) => view.snapshot,
        None => load_snapshot(store, version_id, None, None, Some(pin)).await,
    }
}

/// Gate + append a batch as ONE candidate unit (ProposeClaim is a batch of 1).
pub async fn append_events(
    store: &dyn StorageBackend,
    shapes: &munarium_shapes::ShapeRegistry,
    tenant: &str,
    version_id: &str,
    claims: &[dto::ProposeClaimRequest],
    candidate_text: Option<&str>,
    expected_head: Option<Seq>,
    chronology: Option<&munarium_core::chrono_gate::ChronologyRules>,
) -> Result<CommandOutcome> {
    if claims.is_empty() && candidate_text.is_none() {
        return Err(KernelError::InvalidInput("empty command".into()));
    }
    // Gate decisions are only valid for the head they were computed against,
    // so the append pins the OBSERVED head even when the caller sent none:
    // a concurrent writer advancing the head between snapshot and append
    // fails the batch instead of landing claims gated against stale canon.
    // Without a caller pin that conflict is re-gated and retried here (the
    // caller asked for "append", not "append at head N"); with a caller pin
    // it surfaces as the HeadConflict it is. The batch itself is transactional
    // in the store (append_claims): every claim lands or none does.
    const MAX_REGATE_ATTEMPTS: usize = munarium_limits::Limit::RegateAttempts.max() as usize;
    let mut attempt = 0;
    loop {
        attempt += 1;
        let head_now = store.head(version_id).await?;
        if let Some(expected) = expected_head {
            if expected != head_now {
                return Err(KernelError::HeadConflict {
                    expected,
                    actual: head_now,
                });
            }
        }

        let scope = claims.iter().find_map(|c| c.scope_path.clone());
        let mut candidate = Candidate {
            scope_path: scope,
            text: candidate_text.unwrap_or_default().to_string(),
            ..Default::default()
        };
        for c in claims {
            let p = ProposedClaim {
                claim_type: c.claim_type.convert(),
                subject: c.subject.clone(),
                key: c.key.clone(),
                value: c.value.clone(),
                supersedes_id: c.supersedes_id.clone(),
            };
            match p.claim_type {
                ClaimType::Correction => candidate.corrections.push(p),
                _ => candidate.claims.push(p),
            }
        }

        let snapshot = gate_snapshot(store, version_id, head_now, &candidate, chronology).await?;
        let metadata = store.version_metadata(version_id).await?;
        let policy =
            munarium_core::governance::GovernancePolicy::from_stored_metadata(metadata.as_ref())?;
        let comparisons = policy.comparisons()?;

        let mut findings = run_gates_with_policies(&snapshot, &candidate, &comparisons);
        // The sixth gate (2026-08-17, §13 entry 13): runs only when the
        // version arms a rules asset, right after the five always-on gates,
        // merging into the same block/dispute lifecycle. `now: None`
        // deliberately — deadline-ABSENCE checks need an as-of clock the
        // server does not carry (the same missing assertion-date source
        // that keeps as_of_date rejected); order/contains/overlap/duration
        // violations fire on certainty alone.
        if let Some(rules) = chronology {
            findings.extend(munarium_core::gates::check_chronology(
                &snapshot, &candidate, rules, None,
            ));
        }
        let mut shape_revisions = Vec::new();
        findings.extend(shape_findings(
            shapes,
            tenant,
            claims,
            candidate.scope_path.as_deref(),
            &mut shape_revisions,
        ));
        let blocked = blocked_claim_keys(&findings);

        let batch: Vec<NewClaim> = claims
            .iter()
            .map(|c| {
                let claim_key = format!("{}.{}", c.subject, c.key);
                let status = if blocked.contains(&claim_key) {
                    ClaimStatus::Disputed // blocked, never dropped
                } else {
                    ClaimStatus::Accepted
                };
                to_new_claim(c, status)
            })
            .collect();

        if batch.is_empty() {
            // Text-only candidate: findings but nothing to append.
            persist_findings(store, version_id, head_now, &findings).await;
            return Ok(CommandOutcome {
                claims: Vec::new(),
                findings,
                head_seq: head_now,
            });
        }

        let mut recorded_findings = findings.clone();
        if metadata
            .as_ref()
            .is_some_and(|m| m.get("governance_policy").is_some())
        {
            recorded_findings.push(GateFinding { rule_id: "governance.command-evaluation".into(), severity: Severity::Info,
                message: "Command evaluated under an immutable governance profile".into(), scope_path: candidate.scope_path.clone(),
                detail: Some(serde_json::json!({"schema_version": 1, "version_id": version_id,
                    "snapshot_seq": head_now, "governance_revision": policy.revision()?,
                    "claim_count": batch.len(), "candidate_text": candidate_text, "findings": findings,
                    "shape_revisions": shape_revisions, "chronology_rules": chronology
                })) });
        }
        match store
            .append_evaluated_claims(version_id, batch, head_now, &recorded_findings)
            .await
        {
            Ok(stored) => {
                let head_seq = stored.last().map(|c| c.seq).unwrap_or(head_now);
                return Ok(CommandOutcome {
                    claims: stored,
                    findings,
                    head_seq,
                });
            }
            Err(KernelError::HeadConflict { .. })
                if expected_head.is_none() && attempt < MAX_REGATE_ATTEMPTS =>
            {
                continue; // head moved under us: re-snapshot, re-gate, retry
            }
            Err(e @ KernelError::HeadConflict { .. }) if expected_head.is_none() => {
                // Preserve the conflict's expected and actual sequence numbers.
                munarium_limits::Limit::RegateAttempts.record();
                return Err(e);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Text-only findings retain the legacy best-effort behavior. Claim commands
/// instead persist their findings atomically through append_evaluated_claims.
async fn persist_findings(
    store: &dyn StorageBackend,
    version_id: &str,
    seq: Seq,
    findings: &[GateFinding],
) {
    if findings.is_empty() {
        return;
    }
    if let Err(e) = store.record_findings(version_id, seq, findings).await {
        tracing::warn!(error = %e, version_id, "gate findings returned in the response but NOT persisted");
    }
}

/// The persisted-findings read behind `GET /v1/versions/{id}/findings`.
pub async fn get_findings(
    store: &dyn StorageBackend,
    version_id: &str,
    q: &munarium_core::storage::FindingsQuery,
) -> Result<dto::FindingsResponse> {
    let most = q.limit.unwrap_or(1_000);
    let mut q = q.clone();
    q.limit = Some(match most {
        // The store takes a signed number.
        most if most < i64::MAX as usize => most + 1,
        most => most,
    });
    let mut rows = store.findings(version_id, &q).await?;
    Ok(dto::FindingsResponse {
        truncated: crate::report_page::cut(&mut rows, most),
        findings: rows
            .into_iter()
            .map(|r| dto::StoredFindingDto {
                seq: r.seq,
                finding: (&r.finding).convert(),
            })
            .collect(),
    })
}

pub async fn slice_facts(
    store: &dyn StorageBackend,
    version_id: &str,
    scope_prefix: Option<String>,
    as_of_seq: Option<Seq>,
    statuses: Vec<ClaimStatus>,
    limit: Option<usize>,
) -> Result<dto::FactsResponse> {
    let facts = store
        .slice_facts(
            version_id,
            &FactQuery {
                scope_prefix,
                as_of_seq,
                statuses,
                limit,
            },
        )
        .await?;
    let head_seq = store.head(version_id).await?;
    Ok(dto::FactsResponse {
        facts: facts.into_iter().map(convert).collect(),
        as_of_seq: as_of_seq.unwrap_or(0),
        head_seq,
    })
}

pub async fn compose_context(
    store: &dyn StorageBackend,
    version_id: &str,
    scope: Option<&str>,
    budget_tokens: Option<u64>,
    fact_limit: Option<usize>,
    as_of_seq: Option<Seq>,
    as_of_date: Option<&str>,
) -> Result<dto::ComposedContextDto> {
    if as_of_date.is_some() {
        // Rejected BY DECISION, not by omission (re-affirmed 2026-08-17
        // after the Part I audit): a calendar-date pin needs an
        // assertion-date source — the original kernel resolved dates through
        // per-unit `as_of:` metadata stamped into version metadata, and the server
        // records no equivalent. Resolving against `recorded_at` (ingestion
        // time) would SILENTLY diverge from those semantics whenever
        // ingestion lags assertion, which is exactly the corpus where date
        // pins matter. Until per-event assertion-date metadata exists,
        // rejecting here (the one shared implementation) keeps both planes
        // honest and identical; a future date->seq resolver replaces this
        // guard in place. docs/api/rest.md carries the caller-facing note.
        return Err(KernelError::InvalidInput(
            "as_of_date is not yet implemented; pin with as_of_seq".into(),
        ));
    }
    let snapshot = load_snapshot(store, version_id, None, fact_limit, as_of_seq).await?;
    let ctx = compose(&snapshot, scope, budget_tokens);
    Ok(dto::ComposedContextDto {
        sections: ctx
            .sections
            .iter()
            .map(|(title, body)| dto::SectionDto {
                title: title.clone(),
                body: body.clone(),
            })
            .collect(),
        text: ctx.text(),
        estimated_tokens: ctx.estimated_tokens(),
        content_hash: ctx.content_hash(),
        as_of_seq: as_of_seq.unwrap_or(0),
    })
}

pub async fn get_claim(
    store: &dyn StorageBackend,
    claim_id: &str,
) -> Result<dto::GetClaimResponse> {
    let claim = store
        .get_claim(claim_id)
        .await?
        .ok_or(KernelError::NotFound {
            kind: "claim",
            id: claim_id.to_string(),
        })?;
    let superseded_by = store.superseded_by(claim_id).await?;
    Ok(dto::GetClaimResponse {
        claim: claim.convert(),
        superseded: superseded_by.is_some(),
        superseded_by,
    })
}
