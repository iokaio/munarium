// SPDX-License-Identifier: Apache-2.0
use super::{array, grade, records::seal, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn build(
    plan: &Value,
    manifest: &Value,
    cases: &[Value],
    rows: &mut [Value],
    stop: &str,
) -> Result<Value> {
    let mut stats = grade::Stats::default();
    let mut exclusions: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    let (mut supported, mut statements) = (0u64, 0u64);
    let mut valid = !manifest.is_null() && !stop.contains("changed");
    let mut observed = BTreeMap::new();
    let mut drift = false;
    for (case, row) in cases.iter().zip(rows.iter_mut()) {
        row["ask"] = case["ask"].clone();
        row["split"] = case["split"].clone();
        if row.get("score").is_none() {
            row["score"] = grade::score(case, row)?;
        }
        let score = &row["score"];
        stats.add(case, row, score, true)?;
        let c = &row["turn"]["completion"];
        let receipt = &c["statement_support"];
        let mut omit = |name, reason: &str| {
            exclusions
                .entry(name)
                .or_default()
                .push(json!({"id":case["id"],"reason":reason}));
        };
        let missing = row["reason"].as_str().unwrap_or("no answer");
        let completed = matches!(row["status"].as_str(), Some("abstained" | "completed"));
        let reason = |normal| if completed { normal } else { missing };
        if matches!(row["status"].as_str(), Some("interrupted" | "unexecuted"))
            || row["pins_checked"] == false
        {
            valid = false;
        }
        if !c.is_null() {
            for key in ["provider", "model"] {
                if let Some(prev) = observed.insert(key, c[key].clone()) {
                    drift |= prev != c[key];
                }
            }
        }
        if case["expert"] == true {
            omit("answer_correctness", reason("awaiting expert grade"));
        } else if !case["expect"]["exact_answers"].is_array() {
            omit("answer_correctness", "no exact answer expected");
        } else if score["answer_outcome"] == "not_run" || !completed {
            omit("answer_correctness", missing);
        }
        if case["expect"]["insufficient"] != true {
            omit("correct_refusals", "no refusal expected");
        } else if score["correct_refusal"].is_null() {
            omit("correct_refusals", missing);
        }
        omit(
            "citation_accuracy",
            reason("no per-citation support verdict"),
        );
        if score["citation_resolution"]["total"].as_u64().unwrap_or(0) == 0 {
            omit("reference_resolution", reason("no checkable references"));
        }
        if score["unsupported_numbers"].is_null() {
            omit(
                "unsupported_numbers",
                reason("no usable answer, references or cited text"),
            );
        }
        if receipt.is_object() {
            let checked = receipt["supported"].as_u64().unwrap_or(0);
            supported += checked;
            statements += checked
                + receipt["weak"].as_u64().unwrap_or(0)
                + receipt["unsupported"].as_u64().unwrap_or(0);
            let mut measured = false;
            for item in receipt["results"].as_array().into_iter().flatten() {
                if item["result"] == "not_checked" {
                    omit(
                        "supported_statements",
                        item["reason"].as_str().unwrap_or("not checked"),
                    );
                } else if item["result"] != "not_statement" {
                    measured = true;
                }
                for key in ["model_revision", "limits"] {
                    if !item[key].is_null() {
                        if let Some(prev) = observed.insert(key, item[key].clone()) {
                            drift |= prev != item[key];
                        }
                    }
                }
            }
            if !measured && receipt["not_checked"] == 0 {
                omit("supported_statements", "no statements");
            }
        } else {
            omit("supported_statements", reason("no support receipt"));
        }
        if !completed || row["elapsed_ms"].is_null() {
            omit("latency", missing);
        }
        if !completed
            || row["usage"]["input_tokens"].is_null()
            || row["usage"]["output_tokens"].is_null()
            || c["text"].as_str().unwrap_or("").is_empty()
        {
            omit("tokens", reason("no answer or incomplete usage"));
        }
    }
    let stop = if drift {
        "observed model or support limits changed"
    } else {
        stop
    };
    valid &= !drift;
    if manifest["pins"]["collections"]
        .as_object()
        .is_none_or(|m| m.values().any(|v| v == "unknown"))
    {
        valid = false;
    }
    let mut measures = json!({});
    for (name, n, d) in [
        ("citation_accuracy", 0, 0),
        ("reference_resolution", stats.resolved, stats.total),
        ("supported_statements", supported, statements),
        (
            "unsupported_numbers",
            stats.flagged as u64,
            stats.checked as u64,
        ),
        (
            "correct_refusals",
            stats.refused as u64,
            stats.refusals as u64,
        ),
        (
            "answer_correctness",
            stats.correct as u64,
            stats.answers as u64,
        ),
        ("latency", stats.latencies.len() as u64, cases.len() as u64),
        (
            "tokens",
            stats
                .input
                .checked_add(stats.output)
                .ok_or("usage overflow")?,
            stats.known as u64,
        ),
    ] {
        measures[name] = json!({"numerator":n,"denominator":d,"unmeasured":exclusions.remove(name).unwrap_or_default()});
    }
    measures["latency"]["distribution"] = stats.latency();
    for key in ["input_tokens", "output_tokens"] {
        measures["tokens"][key] = stats.tokens()[key].clone();
    }
    if stats.known == 0 {
        measures["tokens"]["numerator"] = Value::Null;
    }
    let code = if stop.contains("changed") || stats.failed > 0 {
        1
    } else if !valid || !stop.is_empty() {
        3
    } else {
        stats.code()
    };
    let small = cases.len() < 30;
    Ok(seal(
        json!({"schema_version":1,"kind":"result","plan":plan,"manifest":manifest,"valid_frozen":valid,
        "observed":observed,"stop":stop,"small_set":small,"summary":stats.summary(),"exit_code":code,"measures":measures,"rows":rows}),
    ))
}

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
