// SPDX-License-Identifier: Apache-2.0
//! What a session, a runbook and a turn say about one question. The caller
//! makes the requests and hands the replies over.
use super::{array, grade, logical_calls, required, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub struct Session {
    pub id: String,
    pub book: String,
    pub collections: Vec<String>,
}

impl Session {
    /// Reads the reply to a new session on `book`.
    pub fn open(book: &str, v: &Value) -> Result<Self> {
        if v["runbook_ref"] != book {
            return Err("runbook version changed".into());
        }
        let id = required(&v["session_id"])?.to_owned();
        let mut collections = array(&v["permitted_collections"])?
            .iter()
            .map(|c| required(c).map(str::to_owned))
            .collect::<Result<Vec<_>>>()?;
        collections.sort();
        if collections.is_empty() || collections.windows(2).any(|w| w[0] == w[1]) {
            return Err("invalid permitted collections".into());
        }
        Ok(Self {
            id,
            book: book.to_owned(),
            collections,
        })
    }

    /// What a run freezes, from the version of Server and the runbook.
    pub fn pins(&self, version: &Value, info: &Value) -> Result<Value> {
        if info["runbook_ref"] != self.book || info["status"] == "removed" {
            return Err("runbook version changed".into());
        }
        if info["has_completion"] != true {
            return Err("runbook needs completion".into());
        }
        let mut indexes = BTreeMap::new();
        for c in array(&info["collections"])? {
            let name = required(&c["name"])?;
            if self.collections.iter().any(|s| s == name)
                && indexes
                    .insert(name, c["active_index"].as_str().unwrap_or("unknown"))
                    .is_some()
            {
                return Err("ambiguous collection".into());
            }
        }
        if indexes.len() != self.collections.len() {
            return Err("visible collections changed".into());
        }
        let models = &info["models"];
        let mut tasks = BTreeMap::new();
        for task in ["completion", "query_expansion", "intent"] {
            let spec = models["tasks"].get(task).unwrap_or(&models["default"]);
            tasks.insert(task,json!({"provider":spec["provider"].as_str().unwrap_or("unknown"),
                "model":spec["model"].as_str().unwrap_or("unknown"),"tier":spec["tier"].as_str().unwrap_or("unknown")}));
        }
        Ok(
            json!({"server_version":version["version"].as_str().unwrap_or("unknown"),
            "runbook_ref":self.book,"collections":indexes,"models":tasks,"logical_calls":logical_calls(info),
            "retrieval_digest":info.get("retrieval").map(super::digest).unwrap_or_else(||"unknown".into()),
            "statement_limits":"unknown","model_revision":"unknown"}),
        )
    }

    /// The stored turn of a refusal, whose own reply has no receipt. None
    /// if the history is not that of this single question.
    pub fn refused_turn(&self, history: &Value, query: &str) -> Option<Value> {
        let turns = array(&history["turns"]).ok()?;
        if history["session_id"] != self.id
            || history["runbook_ref"] != self.book
            || turns.len() != 1
            || turns[0]["query"] != query
            || turns[0]["completion"]["statement_support"]["refused"] != true
            || turns[0]["completion"]["text"] != ""
        {
            return None;
        }
        let mut turn = turns[0].clone();
        turn["session_id"] = json!(self.id);
        turn["envelopes"] = turn["envelope"].take();
        Some(turn)
    }
}

/// The outcome of a question whose request failed: its status and whether
/// the run has to stop.
pub fn failure(reason: &str) -> (&'static str, bool) {
    if reason == REFUSED {
        ("abstained", false)
    } else if reason.starts_with("HTTP ") && !matches!(reason, "HTTP 401" | "HTTP 403") {
        ("failed", false)
    } else {
        ("interrupted", true)
    }
}

pub const REFUSED: &str = "statement-support-refused";

fn receipt(raw: &Value) -> Result<Value> {
    let mut counts = BTreeMap::<&str, u64>::new();
    let mut rows = vec![];
    for item in raw["results"].as_array().ok_or("invalid support receipt")? {
        let label = required(&item["result"])?;
        if !matches!(
            label,
            "supported" | "weak" | "unsupported" | "not_checked" | "not_statement"
        ) {
            return Err("invalid support result".into());
        }
        *counts.entry(label).or_default() += 1;
        let limits = &item["limits"];
        let mut row = json!({"result":label,"reason":item["reason"].as_str(),
            "start":item["start"].as_u64(),"end":item["end"].as_u64(),"passages":item["passages"].as_u64(),
            "model_revision":item["model_revision"].as_str()});
        if !limits.is_null() {
            row["limits"] = json!({"weak":limits["weak"].as_f64().ok_or("invalid limit")?,
                "supported":limits["supported"].as_f64().ok_or("invalid limit")?});
        }
        rows.push(row);
    }
    let mut v = json!({"mode":required(&raw["mode"])?,"refused":raw["refused"].as_bool().ok_or("missing refusal")?,"results":rows});
    for label in [
        "supported",
        "weak",
        "unsupported",
        "not_checked",
        "not_statement",
    ] {
        let n = counts.get(label).copied().unwrap_or(0);
        if raw[label] != n {
            return Err("inconsistent support counts".into());
        }
        v[label] = json!(n);
    }
    Ok(v)
}

// Map explicit bracket labels only. QA1 checks numbers against cited paths,
// never against all retrieved text. Missing text is unknown, not empty evidence.
fn labels(answer: &str, hits: &[Value]) -> Result<Vec<Value>> {
    let mut refs = vec![];
    let mut rest = answer;
    while let Some((_, after)) = rest.split_once('[') {
        let Some((label, tail)) = after.split_once(']') else {
            break;
        };
        rest = tail;
        let label = label.trim();
        let mut matches = hits.iter().filter(|h| {
            h["source_path"] == label
                || format!(
                    "{}/{}",
                    h["collection"].as_str().unwrap_or(""),
                    h["chunk_id"].as_str().unwrap_or("")
                ) == label
        });
        if let Some(hit) = matches.next() {
            if matches.next().is_some() {
                return Err("ambiguous citation".into());
            }
            refs.push(json!({"source_path":hit["source_path"]}));
        } else if label.contains('/') {
            return Err("unresolved citation".into());
        }
    }
    Ok(refs)
}

pub fn project(
    session: &Session,
    pins: &Value,
    raw: &Value,
    case: &Value,
    passages: bool,
) -> Result<Value> {
    if raw["session_id"] != session.id || raw["ordinal"] != 1 {
        return Err("unexpected session or turn".into());
    }
    let indexes = &pins["collections"];
    let mut observed = BTreeMap::new();
    for envelope in array(&raw["envelopes"])? {
        let name = required(&envelope["collection"])?;
        let index = required(&envelope["envelope"]["index_version"])?;
        if indexes[name] != index || observed.insert(name, index).is_some() {
            return Err("index version changed".into());
        }
    }
    for name in array(&raw["collections_searched"])? {
        if !observed.contains_key(required(name)?) {
            return Err("index version changed or missing".into());
        }
    }
    let mut hits = vec![];
    for hit in array(&raw["hits"]).map_err(|_| "missing or malformed evidence hits")? {
        let name = required(&hit["collection"])?;
        if !observed.contains_key(name) {
            return Err("evidence collection changed".into());
        }
        hits.push(
            json!({"collection":name,"source_path":required(&hit["source_path"])?,
            "chunk_id":required(&hit["chunk_id"])?,"text":hit["text"].as_str()}),
        );
    }
    let c = &raw["completion"];
    let text = c["text"].as_str().ok_or("missing completion")?;
    let mut completion =
        json!({"text":text,"provider":required(&c["provider"])?,"model":required(&c["model"])?});
    // Runbook provider is a configuration name. The completion instead
    // reports its family, which we compare across observed responses.
    let expected = &pins["models"]["completion"]["model"];
    if expected != "unknown" && expected != &completion["model"] {
        return Err("completion model changed".into());
    }
    if let Some(s) = c.get("statement_support") {
        completion["statement_support"] = receipt(s)?;
    }
    let withheld = completion["statement_support"]["refused"] == true;
    if withheld && !text.is_empty() {
        return Err("inconsistent refusal".into());
    }
    if text.trim().is_empty() && !withheld {
        return Err("empty completion".into());
    }
    let mut issues = vec![];
    if raw["coverage"].is_object() && raw["coverage"]["complete"] != true {
        issues.push("incomplete collection coverage".to_owned());
    }
    if !raw["skipped"].is_null() && !array(&raw["skipped"])?.is_empty() {
        issues.push("collection skipped".to_owned());
    }
    if !withheld {
        match labels(text, &hits) {
            Ok(references) => completion["citations"] = json!(references),
            Err(reason) => issues.push(reason),
        }
    }
    let status = if withheld || grade::refused(text) {
        "abstained"
    } else {
        "completed"
    };
    let reason = if withheld {
        "statement-support-refused"
    } else if status == "abstained" {
        "insufficient evidence"
    } else {
        "answer returned"
    };
    // These adapters can map absent usage to zero before it reaches the
    // session DTO. A live zero there is ambiguous, unlike saved QA1 usage.
    let ambiguous = matches!(
        c["provider"].as_str(),
        Some("openai" | "openrouter" | "anthropic")
    );
    let tokens = |key: &str| c[key].as_u64().filter(|n| *n != 0 || !ambiguous);
    let mut row = json!({"id":case["id"],"status":status,"reason":reason,
        "indexes":observed,"turn":{"hits":hits,"completion":completion},
        "usage":{"input_tokens":tokens("input_tokens"),"output_tokens":tokens("output_tokens")}});
    row["score"] = grade::score(case, &row)?;
    if !issues.is_empty() {
        let score = &mut row["score"];
        let checks = score["evidence_checks"]
            .as_array_mut()
            .ok_or("missing evidence checks")?;
        checks.extend(
            issues
                .iter()
                .map(|reason| json!(["evidence", false, reason])),
        );
        score["outcome"] = json!("failed");
        score["evidence_outcome"] = json!("failed");
        score["hard_fail"] = json!(true);
        if score["correct_refusal"].is_boolean() {
            score["correct_refusal"] = json!(false);
        }
    }
    if !passages {
        if let Some(hits) = row["turn"]["hits"].as_array_mut() {
            for hit in hits {
                if let Some(fields) = hit.as_object_mut() {
                    fields.remove("text");
                }
            }
        }
    }
    Ok(row)
}
