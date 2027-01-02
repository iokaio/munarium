// SPDX-License-Identifier: Apache-2.0
use super::{array, Result};
use serde_json::Value;

pub(super) fn display(report: &Value) -> Result<()> {
    let s = &report["summary"];
    eprintln!(
        "{} passed, {} failed, {} not graded. Frozen pins valid: {}. {}",
        s["passed"],
        s["failed"],
        s["not_run"],
        report["valid_frozen"],
        report["stop"].as_str().unwrap_or("")
    );
    if report["small_set"] == true {
        eprintln!("Small set: these results measure only these questions.");
    }
    for name in [
        "answer_correctness",
        "correct_refusals",
        "supported_statements",
        "unsupported_numbers",
        "reference_resolution",
        "citation_accuracy",
        "tokens",
    ] {
        let m = &report["measures"][name];
        eprintln!(
            "{name}: {} / {} ({} unmeasured entries)",
            m["numerator"],
            m["denominator"],
            m["unmeasured"].as_array().map_or(0, Vec::len)
        );
    }
    let latency = &report["measures"]["latency"]["distribution"];
    eprintln!(
        "Latency p50 {} ms, p95 {} ms",
        latency["p50_ms"], latency["p95_ms"]
    );
    for r in array(&report["rows"])? {
        if r["score"]["outcome"] != "passed" || r["status"] == "abstained" {
            eprintln!(
                "{}: {} {}, {}",
                r["id"], r["status"], r["score"]["outcome"], r["reason"]
            );
            let score = &r["score"];
            for name in ["evidence_checks", "answer_checks"] {
                for check in array(&score[name])? {
                    if check[1] != true {
                        eprintln!("  {}: {}", check[0], check[2]);
                    }
                }
            }
            if score["unsupported_numbers"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
            {
                eprintln!("  unsupported numbers: {}", score["unsupported_numbers"]);
            }
            if score["outcome"] == "not_run" && r["status"] == "completed" {
                eprintln!("  awaiting expert grade");
            }
        }
    }
    Ok(())
}
