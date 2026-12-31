// SPDX-License-Identifier: Apache-2.0
//! Frozen evaluations. The network layer never receives a case or a key file.
mod grade;
mod input;
mod journal;
mod records;
mod report;
mod server;

use serde_json::Value;
use std::{collections::BTreeSet, fs, path::Path};

type Result<T> = std::result::Result<T, String>;

fn required(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "invalid or missing text".into())
}
fn array(v: &Value) -> Result<&[Value]> {
    v.as_array()
        .filter(|a| a.len() <= 512)
        .map(Vec::as_slice)
        .ok_or_else(|| "invalid or oversized list".into())
}
fn fields(v: &Value, allowed: &[&str]) -> Result<()> {
    if !v
        .as_object()
        .is_some_and(|m| m.keys().all(|k| allowed.contains(&k.as_str())))
    {
        return Err("invalid object or unknown member".into());
    }
    Ok(())
}
fn questions(v: &Value, live: bool) -> Result<&[Value]> {
    fields(v, &["schema_version", "cases"])?;
    let cases = array(&v["cases"])?;
    if v["schema_version"] != 1 || cases.is_empty() {
        return Err("invalid question set version or empty set".into());
    }
    let mut ids = BTreeSet::new();
    for case in cases {
        let id = required(&case["id"])?;
        if !ids.insert(id) {
            return Err(format!("invalid duplicate id {id:?}"));
        }
        required(&case["ask"])?;
        if live {
            fields(case, &["id", "ask", "split", "expect", "expert"])?;
            required(&case["split"])?;
            if let Some(e) = case.get("expert") {
                if e != true || case.get("expect").is_some() {
                    return Err("invalid expert case".into());
                }
                continue;
            }
        } else if !case["caller"].is_object() {
            return Err("invalid QA1 caller".into());
        }
        grade::expectations(&case["expect"])?;
    }
    Ok(cases)
}
fn read(path: impl AsRef<Path>) -> Result<Value> {
    let path = path.as_ref();
    if !path.is_file() {
        return Err("input must be a regular file".into());
    }
    let bytes = fs::read(path).map_err(|_| "cannot read input")?;
    let value = input::parse(&bytes)?;
    input::check_credential(&value)?;
    Ok(value)
}

const USAGE: &str = "usage: mmctl eval grade KEY RAW | run|resume SET BOOK@VERSION DIR \
    --max-calls N --extra-calls-per-turn N [--passages] | report SET DIR | \
    export RESULT SHEET | import RESULT SHEET GRADES";

fn command(args: &[String]) -> Result<Value> {
    let value = match args {
        [cmd, key, raw] if cmd == "grade" => grade::offline(&read(key)?, &read(raw)?)?,
        [cmd, key, book, dir, options @ ..] if cmd == "run" || cmd == "resume" => {
            journal::run(key, dir, Some((book, options, cmd == "resume")))?
        }
        [cmd, key, dir] if cmd == "report" => journal::run(key, dir, None)?,
        [cmd, path, sheet] if cmd == "export" => records::expert(path, sheet, None)?,
        [cmd, path, sheet, grades] if cmd == "import" => {
            records::expert(path, sheet, Some(grades))?
        }
        _ => return Err(USAGE.into()),
    };
    if value["kind"] == "result" {
        report::display(&value)?;
    }
    Ok(value)
}

pub(super) fn dispatch(args: &[String]) -> ! {
    let code = match command(args) {
        Ok(report) => {
            println!("{report}");
            report["exit_code"].as_i64().unwrap_or(0) as i32
        }
        Err(message) => {
            eprintln!("mmctl eval: {message}");
            2
        }
    };
    std::process::exit(code)
}
