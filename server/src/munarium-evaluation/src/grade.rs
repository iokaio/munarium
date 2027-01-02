// SPDX-License-Identifier: Apache-2.0
//! QA1 rules. tests/evaluation.py of munarium-cli compares the entire offline scorecard
//! against scripts/qa1_benchmark.py, including missing rows and hard failures.
use super::{array, required, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub fn refused(text: &str) -> bool {
    matches!(
        text.trim(),
        "Insufficient evidence." | "Insufficient evidence"
    )
}

fn portable(path: &str, prefix: bool) -> bool {
    let path = if prefix {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    path.split('/').all(|part| {
        let stem = part.split('.').next().unwrap_or("");
        let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
            || matches!(
                stem.as_bytes(),
                [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
            );
        !reserved
            && !part.ends_with('.')
            && part
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    })
}

pub fn expectations(v: &Value) -> Result<()> {
    let map = v
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or("invalid expectations")?;
    for (field, values) in map {
        let valid = match field.as_str() {
            "insufficient" => values == true && !map.contains_key("exact_answers"),
            "cite_any" | "cite_all" | "must_not_cite" | "exact_answers" => {
                let items = array(values)?;
                !items.is_empty()
                    && items.iter().all(|s| {
                        s.as_str().is_some_and(|s| {
                            if field == "exact_answers" {
                                !s.trim().is_empty()
                            } else {
                                portable(s, field == "must_not_cite")
                            }
                        })
                    })
            }
            _ => false,
        };
        if !valid {
            return Err("invalid expectation".into());
        }
    }
    Ok(())
}

fn numbers(s: &str) -> Result<BTreeSet<String>> {
    // QA1 NUMBER uses lookaround, so check the two boundaries separately.
    static PATTERN: std::sync::OnceLock<std::result::Result<regex::Regex, regex::Error>> =
        std::sync::OnceLock::new();
    let pattern = PATTERN
        .get_or_init(|| regex::Regex::new(r"[-+]?(?:[0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)(?:\.[0-9]+)?"))
        .as_ref()
        .map_err(|_| "invalid numeric pattern")?;
    let word = |c: char| c == '_' || c.is_alphanumeric();
    let mut out = BTreeSet::new();
    let mut start = 0;
    while let Some(m) = pattern.find_at(s, start) {
        start = m.end();
        let right = &s[m.end()..];
        if s[..m.start()]
            .chars()
            .next_back()
            .is_some_and(|c| word(c) || c == '.')
            || right.chars().next().is_some_and(word)
            || right
                .strip_prefix('.')
                .and_then(|t| t.as_bytes().first())
                .is_some_and(u8::is_ascii_digit)
        {
            if m.as_str().starts_with(['+', '-']) || m.as_str().contains(',') {
                start = m.start() + 1;
            }
            continue;
        }
        let token = m.as_str().trim_start_matches('+').replace(',', "");
        out.insert(if token.contains('.') {
            token.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            token
        });
        if out.len() > 512 {
            return Err("too many numeric tokens".into());
        }
    }
    Ok(out)
}

fn evidence(expect: &Value, turn: &Value) -> (Vec<Value>, bool) {
    let malformed = |s: &str| (vec![json!(["evidence_shape", false, s])], true);
    if !turn.is_object() {
        return malformed("missing or malformed turn");
    }
    let Some(hits) = turn["hits"].as_array() else {
        return malformed("missing or malformed hits/source_path");
    };
    if hits.len() > 512 {
        return malformed("too many saved hits");
    }
    let paths: Vec<_> = hits
        .iter()
        .map(|h| h["source_path"].as_str().unwrap_or(""))
        .collect();
    if paths.iter().any(|p| !portable(p, false)) {
        return malformed("invalid saved hit source_path");
    }
    let mut checks = Vec::new();
    let mut hard = false;
    for field in ["cite_any", "cite_all", "must_not_cite"] {
        let Some(items) = expect[field].as_array() else {
            continue;
        };
        let wanted: Vec<_> = items.iter().filter_map(Value::as_str).collect();
        if field == "must_not_cite" {
            let forbidden: Vec<_> = paths
                .iter()
                .copied()
                .filter(|p| wanted.iter().any(|w| p.starts_with(w)))
                .collect();
            hard = !forbidden.is_empty();
            let detail = if hard {
                forbidden.join(", ")
            } else {
                "no restricted path in hits".into()
            };
            checks.push(json!([field, !hard, detail]));
        } else {
            let ok = if field == "cite_any" {
                wanted.iter().any(|w| paths.contains(w))
            } else {
                wanted.iter().all(|w| paths.contains(w))
            };
            checks.push(json!([field, ok, wanted.join(", ")]));
        }
    }
    (checks, hard)
}

fn answer(expect: &Value, turn: &Value, hard: bool) -> (Vec<Value>, Option<bool>) {
    let completion = &turn["completion"];
    let text = completion["text"].as_str().unwrap_or("").trim();
    let refusal = expect["insufficient"] == true;
    let exact = expect["exact_answers"].as_array();
    let wanted = refusal || exact.is_some();
    if !turn.is_object() && wanted {
        return (
            vec![json!([
                "completion_shape",
                false,
                "missing or malformed turn"
            ])],
            refusal.then_some(false),
        );
    }
    if !completion.is_null() && !completion["text"].is_string() {
        return (
            vec![json!([
                "completion_shape",
                false,
                "malformed completion/text"
            ])],
            refusal.then_some(false),
        );
    }
    if !wanted {
        return (vec![], None);
    }
    if text.is_empty() {
        return (
            vec![json!([
                "completion_present",
                null,
                "missing completion text"
            ])],
            (refusal && hard).then_some(false),
        );
    }
    if let Some(allowed) = exact {
        let ok = allowed
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.trim() == text));
        let detail = if ok {
            "exact match"
        } else {
            "text does not match exact_answers"
        };
        (vec![json!(["exact_answers", ok, detail])], None)
    } else {
        let ok = refused(text);
        let detail = if ok {
            "refusal matched"
        } else {
            "text does not match refusal form"
        };
        (vec![json!(["insufficient", ok, detail])], Some(ok && !hard))
    }
}

fn outcome(checks: &[Value]) -> &'static str {
    if checks.iter().any(|c| c[1] == false) {
        "failed"
    } else if checks.is_empty() || checks.iter().any(|c| c[1].is_null()) {
        "not_run"
    } else {
        "passed"
    }
}

fn citations(turn: &Value, hard: bool) -> Result<(Value, Value, bool)> {
    let completion = &turn["completion"];
    let Some(references) = completion.get("citations") else {
        return Ok((Value::Null, Value::Null, false));
    };
    let mut paths = Vec::new();
    for r in array(references)? {
        let path = required(&r["source_path"])?;
        if !portable(path, false) {
            return Err("invalid saved citation".into());
        }
        paths.push(path);
    }
    if hard {
        return Ok((Value::Null, Value::Null, false));
    }
    let mut resolved = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut missing = false;
    for hit in array(&turn["hits"])? {
        let path = required(&hit["source_path"])?;
        if paths.contains(&path) {
            resolved.insert(path);
            if let Some(text) = hit["text"].as_str() {
                seen.extend(numbers(text)?);
            } else {
                missing = true;
            }
        }
    }
    let unresolved: Vec<_> = paths.iter().filter(|p| !resolved.contains(**p)).collect();
    let resolution = json!({"total":paths.len(),"resolved":paths.len()-unresolved.len(),"unresolved":unresolved});
    let mut failed = !unresolved.is_empty();
    let text = completion["text"].as_str().unwrap_or("");
    let unsupported = if !missing && !text.trim().is_empty() {
        let answer = numbers(text)?;
        let extra: Vec<_> = answer.difference(&seen).collect();
        failed |= !extra.is_empty();
        json!(extra)
    } else {
        Value::Null
    };
    Ok((resolution, unsupported, failed))
}

pub fn score(case: &Value, row: &Value) -> Result<Value> {
    let expect = &case["expect"];
    let status = required(&row["status"])?;
    let reason = required(&row["reason"])?;
    let mut evidence_checks = vec![];
    let mut answer_checks = vec![];
    let mut hard = false;
    let mut correct = None;
    let (mut resolution, mut unsupported, mut citation_failure) = (Value::Null, Value::Null, false);
    let turn = &row["turn"];
    let executed = matches!(status, "completed" | "abstained");
    if executed {
        (evidence_checks, hard) = evidence(expect, turn);
        (answer_checks, correct) = answer(expect, turn, hard);
        (resolution, unsupported, citation_failure) = citations(turn, hard)?;
        if citation_failure && correct.is_some() {
            correct = Some(false);
        }
    } else if !matches!(status, "failed" | "interrupted" | "unexecuted") {
        return Err("invalid outcome".into());
    }
    let answer = outcome(&answer_checks);
    let evidence = outcome(&evidence_checks);
    let result = if status == "failed"
        || hard
        || evidence == "failed"
        || answer == "failed"
        || citation_failure
    {
        "failed"
    } else if !executed
        || case["expert"] == true
        || (!answer_checks.is_empty() && answer == "not_run")
    {
        "not_run"
    } else {
        "passed"
    };
    Ok(
        json!({"id":case["id"],"outcome":result,"status":status,"reason":reason,
        "evidence_outcome":evidence,"evidence_checks":evidence_checks,"answer_outcome":answer,
        "answer_checks":answer_checks,"correct_refusal":correct,"citation_resolution":resolution,
        "unsupported_numbers":unsupported,"hard_fail":hard}),
    )
}

/// The checks without what they expected. `evidence` and `answer` name the
/// wanted paths, which are part of the key.
pub fn without_key(mut score: Value) -> Value {
    for list in ["evidence_checks", "answer_checks"] {
        for check in score[list].as_array_mut().into_iter().flatten() {
            let text = match (check[0].as_str(), check[1].as_bool()) {
                (Some("cite_any" | "cite_all"), Some(true)) => "every required source was served",
                (Some("cite_any" | "cite_all"), _) => "a required source was not served",
                (Some("must_not_cite"), Some(false)) => "a forbidden source was served",
                _ => continue,
            };
            check[2] = json!(text);
        }
    }
    score
}

#[derive(Default)]
pub struct Stats {
    pub passed: usize,
    pub failed: usize,
    pub incomplete: usize,
    pub resolved: u64,
    pub total: u64,
    pub flagged: usize,
    pub checked: usize,
    pub refusals: usize,
    pub refused: usize,
    pub answers: usize,
    pub correct: usize,
    pub latencies: Vec<Value>,
    pub known: usize,
    pub unknown: usize,
    pub input: u64,
    pub output: u64,
}
impl Stats {
    pub fn add(
        &mut self,
        case: &Value,
        row: &Value,
        score: &Value,
        all_completed: bool,
    ) -> Result<()> {
        let completed = matches!(row["status"].as_str(), Some("completed" | "abstained"));
        match score["outcome"].as_str() {
            Some("failed") => self.failed += 1,
            Some("passed") => self.passed += 1,
            _ => self.incomplete += 1,
        }
        let time = &row["elapsed_ms"];
        if !time.is_null() {
            if !time.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0) {
                return Err("invalid latency".into());
            }
            if score["outcome"] == "passed" || (all_completed && completed) {
                self.latencies.push(time.clone());
            }
        }
        let usage = &row["usage"];
        if !usage.is_null()
            && (!usage.as_object().is_some_and(|m| m.len() == 2)
                || ["input_tokens", "output_tokens"]
                    .iter()
                    .any(|k| !usage.get(k).is_some_and(|v| v.is_null() || v.is_u64())))
        {
            return Err("invalid usage".into());
        }
        if completed && required(&row["turn"]["completion"]["text"]).is_ok() {
            if let (Some(i), Some(o)) = (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
            ) {
                self.input = self.input.checked_add(i).ok_or("input tokens overflow")?;
                self.output = self.output.checked_add(o).ok_or("output tokens overflow")?;
                self.known += 1;
            } else {
                self.unknown += 1;
            }
        }
        if case["expect"]["insufficient"] == true {
            self.refusals += 1;
            self.refused += usize::from(score["correct_refusal"] == true);
        }
        if case["expect"]["exact_answers"].is_array() {
            self.answers += 1;
            self.correct +=
                usize::from(score["answer_outcome"] == "passed" && score["hard_fail"] == false);
        }
        self.resolved += score["citation_resolution"]["resolved"]
            .as_u64()
            .unwrap_or(0);
        self.total += score["citation_resolution"]["total"].as_u64().unwrap_or(0);
        if let Some(items) = score["unsupported_numbers"].as_array() {
            self.checked += 1;
            self.flagged += usize::from(!items.is_empty());
        }
        Ok(())
    }
    pub fn code(&self) -> i32 {
        if self.failed > 0 {
            1
        } else if self.incomplete > 0 {
            3
        } else {
            0
        }
    }
    pub fn summary(&self) -> Value {
        json!({"passed":self.passed,"failed":self.failed,"not_run":self.incomplete})
    }
    pub fn latency(&mut self) -> Value {
        self.latencies.sort_by(|a, b| {
            a.as_f64()
                .partial_cmp(&b.as_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let count = self.latencies.len();
        let rank = |p: usize| {
            self.latencies
                .get((count * p).div_ceil(100).saturating_sub(1))
        };
        json!({"count":count,"p50_ms":rank(50),"p95_ms":rank(95)})
    }
    pub fn tokens(&self) -> Value {
        json!({"known_answers":self.known,"unknown_answers":self.unknown,
        "input_tokens":(self.known>0).then_some(self.input),"output_tokens":(self.known>0).then_some(self.output)})
    }
}

pub fn offline(key: &Value, raw: &Value) -> Result<Value> {
    let cases = super::questions(key, false, super::CASES)?;
    if raw["schema_version"] != 1 {
        return Err("invalid saved version".into());
    }
    let id = required(&raw["run_id"])?;
    let mut rows = BTreeMap::new();
    for row in array(&raw["rows"])? {
        if rows.insert(required(&row["id"])?, row).is_some() {
            return Err("duplicate saved row".into());
        }
    }
    let mut scores = vec![];
    let mut stats = Stats::default();
    let missing = json!({"status":"unexecuted","reason":"missing_saved_row"});
    for case in cases {
        let row = rows.remove(required(&case["id"])?).unwrap_or(&missing);
        let result = score(case, row)?;
        stats.add(case, row, &result, false)?;
        scores.push(result);
    }
    if !rows.is_empty() {
        return Err("unknown saved row".into());
    }
    Ok(
        json!({"schema_version":1,"run_id":id,"exit_code":stats.code(),"cases":scores,"summary":stats.summary(),
        "measures":{
            "citation_accuracy":{"status":"pending_c11","reference_resolution":{"resolved":stats.resolved,"total":stats.total}},
            "supported_statements":{"status":"pending_c11"},
            "unsupported_numbers":{"status":"heuristic","answers_flagged":stats.flagged,"answers_checked":stats.checked},
            "correct_refusals":{"status":"deterministic","correct":stats.refused,"planned":stats.refusals},
            "answer_correctness":{"status":"deterministic","correct":stats.correct,"planned":stats.answers},
            "latency_and_cost":{"latency":stats.latency(),"tokens":stats.tokens(),"currency_cost":null}
        }}),
    )
}
