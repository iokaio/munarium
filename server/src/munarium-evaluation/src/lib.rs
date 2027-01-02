// SPDX-License-Identifier: Apache-2.0
//! The rules of frozen evaluations, without network or storage. `mmctl` and
//! the console use the same code, so both give the same figures.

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

pub mod grade;
mod input;
pub mod report;
pub mod turn;

pub use input::parse;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub type Result<T> = std::result::Result<T, String>;

/// Questions in a file of `mmctl`, and entries in one list of a case.
pub const CASES: usize = 512;

/// The reason of a run whose evidence contained its own answer key.
pub const KEY_SERVED: &str = "the evidence contained the answer key of this run";

/// Whether this reason makes the whole result invalid. Such a run cannot
/// be continued.
pub fn invalidates(stop: &str) -> bool {
    stop.contains("changed") || stop == KEY_SERVED
}

pub fn required(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "invalid or missing text".into())
}

pub fn array(v: &Value) -> Result<&[Value]> {
    list(v, CASES)
}

fn list(v: &Value, most: usize) -> Result<&[Value]> {
    v.as_array()
        .filter(|a| a.len() <= most)
        .map(Vec::as_slice)
        .ok_or_else(|| "invalid or oversized list".into())
}

pub fn fields(v: &Value, allowed: &[&str]) -> Result<()> {
    if !v
        .as_object()
        .is_some_and(|m| m.keys().all(|k| allowed.contains(&k.as_str())))
    {
        return Err("invalid object or unknown member".into());
    }
    Ok(())
}

/// The checked cases of a question file, `most` at the most. Errors name the
/// position of a case and quote nothing from it.
pub fn questions(v: &Value, live: bool, most: usize) -> Result<&[Value]> {
    fields(v, &["schema_version", "cases"])?;
    let cases = list(&v["cases"], most)?;
    if v["schema_version"] != 1 || cases.is_empty() {
        return Err("invalid question set version or empty set".into());
    }
    let mut ids = BTreeSet::new();
    for (i, case) in cases.iter().enumerate() {
        check(case, live, &mut ids).map_err(|e| format!("case {}: {e}", i + 1))?;
    }
    Ok(cases)
}

fn check<'a>(case: &'a Value, live: bool, ids: &mut BTreeSet<&'a str>) -> Result<()> {
    if !ids.insert(required(&case["id"])?) {
        return Err("invalid duplicate id".into());
    }
    required(&case["ask"])?;
    if live {
        fields(case, &["id", "ask", "split", "expect", "expert"])?;
        required(&case["split"])?;
        if let Some(e) = case.get("expert") {
            if e != true || case.get("expect").is_some() {
                return Err("invalid expert case".into());
            }
            return Ok(());
        }
    } else if !case["caller"].is_object() {
        return Err("invalid QA1 caller".into());
    }
    grade::expectations(&case["expect"])
}

/// What the measures need to know about a case after its key is gone: which
/// kind of expectation it has. It holds no expected answer and no path.
pub fn outline(case: &Value) -> Value {
    let mut outline = json!({"id":case["id"],"ask":case["ask"],"split":case["split"]});
    if case["expert"] == true {
        outline["expert"] = json!(true);
        return outline;
    }
    outline["expect"] = json!({});
    if case["expect"]["insufficient"] == true {
        outline["expect"]["insufficient"] = json!(true);
    }
    if case["expect"]["exact_answers"].is_array() {
        outline["expect"]["exact_answers"] = json!([]);
    }
    outline
}

pub fn digest(v: &Value) -> String {
    use sha2::Digest as _;
    format!(
        "sha256:{}",
        hex::encode(sha2::Sha256::digest(v.to_string().as_bytes()))
    )
}

pub fn seal(mut v: Value) -> Value {
    v["id"] = json!(digest(&v));
    v
}

/// Model calls of one turn that Server makes itself.
pub fn logical_calls(info: &Value) -> u64 {
    // Allow one truncation retry and up to two corrective completions.
    4 + u64::from(!info["retrieval"]["model_query_expansion"].is_null())
        + u64::from(info["models"]["tasks"].get("intent").is_some())
}

/// The most model calls that `n` questions can make.
pub fn bound(logical: u64, extra: u64, n: u64) -> Option<u64> {
    logical.checked_mul(3)?.checked_add(extra)?.checked_mul(n)
}

/// Whether a text has the form of a question file: one of its members in
/// JSON. An expected answer on its own is ordinary text.
pub fn key_form(text: &str) -> bool {
    const MEMBERS: [(&str, &str); 6] = [
        ("expect", "{"),
        ("exact_answers", "["),
        ("cite_any", "["),
        ("cite_all", "["),
        ("must_not_cite", "["),
        ("insufficient", "true"),
    ];
    MEMBERS.iter().any(|(name, start)| {
        text.match_indices(&format!("\"{name}\"")).any(|(i, m)| {
            text[i + m.len()..]
                .trim_start()
                .strip_prefix(':')
                .is_some_and(|rest| rest.trim_start().starts_with(start))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(expect: Value) -> Value {
        json!({"id":"q","ask":"Which lamp?","split":"test","expect":expect})
    }

    #[test]
    fn only_the_form_of_a_question_file_counts_as_a_key() {
        let file = json!({"schema_version":1,"cases":[case(json!({"exact_answers":["Blue"]}))]});
        for text in [
            file.to_string(),
            serde_json::to_string_pretty(&file).unwrap(),
            r#""must_not_cite" : [ "private/" ]"#.into(),
        ] {
            assert!(key_form(&text), "{text}");
        }
        for text in ["Blue", "The lamp is Blue.", "expect: exact_answers", ""] {
            assert!(!key_form(text), "{text}");
        }
    }

    #[test]
    fn errors_and_outlines_hold_nothing_from_the_key() {
        const MARK: &str = "zq-unique-7731";
        let good = case(json!({"exact_answers":[MARK],"cite_any":["zq-unique-7731.md"]}));
        let sets = [
            json!({"schema_version":1,"cases":[good, good]}),
            json!({"schema_version":1,"cases":[case(json!({"exact_answers":MARK}))]}),
            json!({"schema_version":1,"cases":[case(json!({MARK:true}))]}),
            json!({"schema_version":1,"cases":[],"extra":MARK}),
        ];
        for set in &sets {
            let error = questions(set, true, CASES).unwrap_err();
            assert!(!error.contains(MARK), "{error}");
        }
        let error = parse(format!("{{\"{MARK}\":1,\"{MARK}\":2}}").as_bytes()).unwrap_err();
        assert!(!error.contains(MARK), "{error}");
        assert!(!outline(&good).to_string().contains(MARK));
        let row = json!({"status":"completed","reason":"answer returned","turn":{
            "hits":[{"source_path":"other.md"}],"completion":{"text":"wrong"}}});
        let score = grade::score(&good, &row).unwrap();
        assert!(score.to_string().contains(MARK));
        let kept = grade::without_key(score);
        assert!(!kept.to_string().contains(MARK));
        assert_eq!(kept["outcome"], "failed");
    }

    #[test]
    fn a_larger_limit_admits_more_questions() {
        let cases: Vec<_> = (0..=CASES)
            .map(|i| json!({"id":i.to_string(),"ask":"a","split":"s","expert":true}))
            .collect();
        let set = json!({"schema_version":1,"cases":cases});
        assert!(questions(&set, true, CASES).is_err());
        assert!(questions(&set, true, CASES + 1).is_ok());
    }
}
