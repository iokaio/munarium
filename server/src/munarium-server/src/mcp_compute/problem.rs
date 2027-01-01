// SPDX-License-Identifier: Apache-2.0
//! Only the MCP representation carries source positions and compute details.
use crate::{
    error::CustomError,
    mcp_tools::{custom_problem, kernel_problem},
};
use axum::http::StatusCode;
use munarium_core::KernelError;
use serde_json::{json, Value};
use tonic::Code;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Invalid,
    Failed,
    Limit,
    NotComputable,
    Incomplete,
    Timeout,
    Unavailable,
}

impl Kind {
    fn error(self, detail: &str) -> CustomError {
        use Kind::*;
        let (slug, title, status, code) = match self {
            Invalid => (
                "program-invalid",
                "Invalid program",
                StatusCode::BAD_REQUEST,
                Code::InvalidArgument,
            ),
            Failed => (
                "program-failed",
                "Program failed",
                StatusCode::UNPROCESSABLE_ENTITY,
                Code::FailedPrecondition,
            ),
            Limit => (
                "program-limit",
                "Program limit reached",
                StatusCode::UNPROCESSABLE_ENTITY,
                Code::ResourceExhausted,
            ),
            NotComputable => (
                "evidence-not-computable",
                "Evidence cannot be computed over",
                StatusCode::UNPROCESSABLE_ENTITY,
                Code::FailedPrecondition,
            ),
            Incomplete => (
                "evidence-incomplete",
                "Incomplete evidence",
                StatusCode::UNPROCESSABLE_ENTITY,
                Code::FailedPrecondition,
            ),
            Timeout => (
                "compute-timeout",
                "Computation timed out",
                StatusCode::GATEWAY_TIMEOUT,
                Code::DeadlineExceeded,
            ),
            Unavailable => (
                "compute-unavailable",
                "Computation unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
                Code::Unavailable,
            ),
        };
        CustomError {
            slug,
            status,
            code,
            title,
            detail: detail[..detail.floor_char_boundary(1024)].into(),
        }
    }

    pub(super) fn problem(self, detail: &str) -> Value {
        custom_problem(self.error(detail))
    }
}

pub(super) fn invalid(detail: &str) -> Value {
    kernel_problem(&KernelError::InvalidInput(detail.into()))
}
pub(super) fn timeout() -> Value {
    Kind::Timeout.problem("The Code Mode deadline elapsed. No result was released.")
}
pub(super) fn unavailable() -> Value {
    Kind::Unavailable.problem(
        "A compatible compute worker could not be reached or its response could not be verified.",
    )
}
pub(super) fn worker_without_large() -> Value {
    Kind::Unavailable.problem("This table needs the large setting, and the compute worker does not have it. Ask the operator to set COMPUTE_LARGE=enabled for the worker.")
}
pub(super) fn coverage_too_large(count: usize, needed: usize) -> Value {
    custom_problem(CustomError::mcp_result_too_large(format!(
        "The list of {count} denied column names is too long for this reply. Complete coverage requires a reply limit of at least {needed} bytes. Ask the operator to raise MUNARIUM_MCP_RESULT_MAX_BYTES."
    )))
}
pub(super) fn too_large() -> Value {
    custom_problem(CustomError::mcp_result_too_large(
        "The complete Code Mode reply exceeds the configured MCP output bound. Use fewer columns or ask the operator to raise MUNARIUM_MCP_RESULT_MAX_BYTES.".into(),
    ))
}
pub(super) fn audit(executed: Option<bool>) -> Value {
    let mut error = CustomError::mcp_audit_unavailable();
    if executed != Some(false) {
        error.title = "MCP completion unavailable";
        error.detail =
            "Server could not confirm the completion record. The result is withheld.".into();
    }
    let mut p = custom_problem(error);
    if let Some(flag) = executed {
        p["executed"] = json!(flag);
    }
    p
}
pub(super) fn evidence(
    incomplete: bool,
    reason: &str,
    limit: Option<&str>,
    profile: &str,
) -> Value {
    let mut p = if incomplete {
        Kind::Incomplete.problem("The table is truncated or disagrees with the sealed manifest.")
    } else {
        Kind::NotComputable.problem(&format!("Code Mode requires a complete canon@1 CSV table with unique column names within the {profile} profile limits."))
    };
    p["reason"] = json!(reason);
    if let Some(limit) = limit {
        p["limit"] = json!(limit);
    }
    p
}
pub(super) fn mismatch(caller: bool) -> Value {
    custom_problem(CustomError::evidence_hash_mismatch(
        if caller {
            "The supplied artifact_hash differs from the manifest. Describe the evidence again."
        } else {
            "The stored evidence bytes differ from the manifest. Contact the evidence operator."
        }
        .into(),
    ))
}

const LIMITS: &[&str] = &[
    "",
    "work",
    "memory",
    "output",
    "rows",
    "table_bytes",
    "program_bytes",
];
const REASONS: &[&str] = &[
    "",
    "busy",
    "deadline",
    "duplicate_columns",
    "engine_fault",
    "header_mismatch",
    "incompatible",
    "invalid_columns",
    "invalid_reply",
    "limit",
    "malformed_csv",
    "metadata",
    "row_count_mismatch",
    "stored_bytes",
    "table_too_large",
    "too_many_rows",
];
// Even a bad program encoding here is a transport failure. Server sent a UTF-8 string.
const WORKER_FAILURES: &[&str] = &[
    "cancelled",
    "child",
    "chunk_length",
    "encoding",
    "frame_order",
    "program_hash_mismatch",
    "short_input",
    "shutdown",
    "spawn",
    "transfer",
];

pub(super) fn worker(f: &munarium_compute_wire::v2::Failure, profile: &str) -> Value {
    use munarium_compute_wire::v2::FailureKind::*;
    if !f.valid() {
        return unavailable();
    }
    let limit = f.limit.as_str();
    let reason = f.reason.as_str();
    if !LIMITS.contains(&limit) {
        tracing::error!(limit, "Unknown compute worker limit");
        return unavailable();
    }
    if WORKER_FAILURES.contains(&reason) {
        return unavailable();
    }
    if !REASONS.contains(&reason) {
        tracing::error!(reason, "Unknown compute worker reason");
        return unavailable();
    }
    if reason == "engine_fault" {
        tracing::error!("Compute engine fault during execution");
        return Kind::Unavailable.problem("The engine failed after execution started. The same input may fail again. Contact the operator.");
    }
    let mut p = match f.kind() {
        ProgramInvalid | ProgramFailed => {
            let (kind, default) = if f.kind() == ProgramInvalid {
                (Kind::Invalid, "The worker rejected the program.")
            } else {
                (Kind::Failed, "The program failed.")
            };
            let mut p = kind.problem(if f.message.is_empty() {
                default
            } else {
                &f.message
            });
            if let Some(line) = f.line {
                p["line"] = json!(line)
            }
            if let Some(column) = f.column {
                p["column"] = json!(column)
            }
            p
        }
        ProgramLimit => {
            Kind::Limit.problem(&format!("The program exceeded a {profile} profile limit."))
        }
        EvidenceNotComputable | EvidenceIncomplete => {
            evidence(f.kind() == EvidenceIncomplete, reason, None, profile)
        }
        EvidenceHashMismatch => mismatch(false),
        Overloaded => custom_problem(CustomError::overloaded()),
        ComputeTimeout => timeout(),
        _ => unavailable(),
    };
    if !limit.is_empty() {
        p["limit"] = json!(limit)
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_worker_failures_are_not_unknown_reasons() {
        use munarium_compute_wire::v2::{Failure, FailureKind};
        for reason in [
            "cancelled",
            "child",
            "encoding",
            "shutdown",
            "spawn",
            "transfer",
        ] {
            assert!(WORKER_FAILURES.contains(&reason));
            let p = worker(
                &Failure::new(FailureKind::ComputeUnavailable, reason, "private"),
                "standard",
            );
            assert_eq!(p, unavailable());
        }
        assert!(!WORKER_FAILURES.contains(&"future_worker_fault"));
    }

    #[test]
    fn server_and_worker_diagnostic_codes_agree() {
        use std::collections::BTreeSet;
        use std::path::Path;
        // Compare on a joined checkout without adding a Cargo dependency.
        // Server also builds standalone, where the compute workspace is absent.
        let root = Path::new("../../compute/worker");
        if !root.exists() {
            eprintln!("SKIPPED: worker source is not present in this Server checkout");
            return;
        }
        let metrics = std::fs::read_to_string(root.join("src/metrics.rs")).unwrap();
        let allowed = metrics
            .split_once("fn diagnostic(")
            .unwrap()
            .1
            .split_once("match code {")
            .unwrap()
            .1
            .split_once("=> code")
            .unwrap()
            .0;
        let worker: BTreeSet<_> = allowed
            .split('|')
            .map(|s| {
                s.trim()
                    .strip_prefix('"')
                    .unwrap()
                    .strip_suffix('"')
                    .unwrap()
            })
            .collect();
        let server: BTreeSet<_> = LIMITS
            .iter()
            .chain(REASONS)
            .chain(WORKER_FAILURES)
            .copied()
            .collect();
        assert_eq!(worker, server);
    }

    #[test]
    fn codes_and_positions_are_mcp_only() {
        use Kind::*;
        for (kind, slug, http, grpc) in [
            (Invalid, "program-invalid", 400, Code::InvalidArgument),
            (Failed, "program-failed", 422, Code::FailedPrecondition),
            (Limit, "program-limit", 422, Code::ResourceExhausted),
            (
                NotComputable,
                "evidence-not-computable",
                422,
                Code::FailedPrecondition,
            ),
            (
                Incomplete,
                "evidence-incomplete",
                422,
                Code::FailedPrecondition,
            ),
            (Timeout, "compute-timeout", 504, Code::DeadlineExceeded),
            (Unavailable, "compute-unavailable", 503, Code::Unavailable),
        ] {
            let e = kind.error(&"€".repeat(500));
            assert_eq!(
                (e.slug, e.status.as_u16(), e.to_status().code()),
                (slug, http, grpc)
            );
            let p = custom_problem(e);
            assert_eq!(p["detail"].as_str().unwrap().len(), 1023);
            for field in ["line", "column", "limit", "reason"] {
                assert!(p.get(field).is_none());
            }
            if http >= 500 {
                assert_eq!(p["retryable"], false);
                assert_eq!(p["retry_action"], "retry_later");
            } else {
                assert!(p.get("retryable").is_none() && p.get("retry_action").is_none());
            }
        }
    }

    #[test]
    fn only_program_diagnostics_reach_the_caller() {
        use munarium_compute_wire::v2::{Failure, FailureKind::*};
        for (kind, reason, slug) in [
            (ProgramInvalid, "", "program-invalid"),
            (ProgramFailed, "", "program-failed"),
            (ProgramLimit, "limit", "program-limit"),
            (ComputeTimeout, "deadline", "compute-timeout"),
            (Overloaded, "busy", "overloaded"),
            (EvidenceIncomplete, "malformed_csv", "evidence-incomplete"),
            (
                EvidenceNotComputable,
                "table_too_large",
                "evidence-not-computable",
            ),
            (
                ComputeUnavailable,
                "program_hash_mismatch",
                "compute-unavailable",
            ),
            (ComputeUnavailable, "engine_fault", "compute-unavailable"),
            (InvalidInput, "frame_order", "compute-unavailable"),
            (
                EvidenceHashMismatch,
                "stored_bytes",
                "evidence-hash-mismatch",
            ),
            (EvidenceIncomplete, "future_reason", "compute-unavailable"),
        ] {
            let mut f = Failure::new(kind, reason, "private cell");
            f.line = Some(3);
            f.column = Some(7);
            if kind == ProgramLimit {
                f.limit = "memory".into()
            }
            let p = worker(&f, "standard");
            assert!(p["type"].as_str().unwrap().ends_with(slug));
            let diagnostic = matches!(kind, ProgramInvalid | ProgramFailed);
            assert_eq!(p.to_string().contains("private cell"), diagnostic);
            assert_eq!(p["line"] == 3, diagnostic);
            assert_eq!(p["column"] == 7, diagnostic);
            if kind == ProgramLimit {
                assert_eq!(p["limit"], "memory")
            }
        }
        let mut f = Failure::limited(ProgramLimit, "future_limit");
        assert!(worker(&f, "standard")["type"]
            .as_str()
            .unwrap()
            .ends_with("compute-unavailable"));
        f.kind = ProgramFailed as i32;
        f.limit.clear();
        f.message = "x".repeat(1025);
        assert!(worker(&f, "standard")["type"]
            .as_str()
            .unwrap()
            .ends_with("compute-unavailable"));
    }
}
