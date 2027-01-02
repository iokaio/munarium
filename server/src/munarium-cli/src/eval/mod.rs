// SPDX-License-Identifier: Apache-2.0
//! Frozen evaluations. The network layer never receives a case or a key file.
mod html;
mod input;
mod journal;
mod records;
mod report;
mod server;

use munarium_evaluation::{array, digest, fields, grade, parse, required, seal, Result, CASES};
use serde_json::Value;
use std::{fs, path::Path};

fn questions(v: &Value, live: bool) -> Result<&[Value]> {
    munarium_evaluation::questions(v, live, CASES).map_err(|e| {
        // The shared rule quotes nothing. Here the file belongs to the caller.
        let mut seen = std::collections::BTreeSet::new();
        let mut ids = v["cases"].as_array().into_iter().flatten();
        match ids.find_map(|c| c["id"].as_str().filter(|id| !seen.insert(*id))) {
            Some(id) if e.ends_with("duplicate id") => format!("{e} {id:?}"),
            _ => e,
        }
    })
}
fn read(path: impl AsRef<Path>) -> Result<Value> {
    let path = path.as_ref();
    if !path.is_file() {
        return Err("input must be a regular file".into());
    }
    let bytes = fs::read(path).map_err(|_| "cannot read input")?;
    let value = parse(&bytes)?;
    input::check_credential(&value)?;
    Ok(value)
}

const USAGE: &str = "usage: mmctl eval grade KEY RAW | run|resume SET BOOK@VERSION DIR \
    --max-calls N --extra-calls-per-turn N [--passages] | report SET DIR [--html] | \
    export RESULT SHEET | import RESULT SHEET GRADES";

fn command(args: &[String]) -> Result<i32> {
    let mut html_set = None;
    let value = match args {
        [cmd, key, raw] if cmd == "grade" => grade::offline(&read(key)?, &read(raw)?)?,
        [cmd, key, book, dir, options @ ..] if cmd == "run" || cmd == "resume" => {
            journal::run(&read(key)?, dir, Some((book, options, cmd == "resume")))?
        }
        [cmd, key, dir] if cmd == "report" => journal::run(&read(key)?, dir, None)?,
        [cmd, key, dir, flag] if cmd == "report" && flag == "--html" => {
            // Render the same bytes the journal checked against the plan.
            let set = read(key)?;
            let report = journal::run(&set, dir, None)?;
            html_set = Some(set);
            report
        }
        [cmd, path, sheet] if cmd == "export" => records::expert(path, sheet, None)?,
        [cmd, path, sheet, grades] if cmd == "import" => {
            records::expert(path, sheet, Some(grades))?
        }
        _ => return Err(USAGE.into()),
    };
    if let Some(set) = html_set {
        println!("{}", html::render(&value, &set)?);
    } else {
        if value["kind"] == "result" {
            report::display(&value)?;
        }
        println!("{value}");
    }
    Ok(value["exit_code"].as_i64().unwrap_or(0) as i32)
}

pub(super) fn dispatch(args: &[String]) -> ! {
    let code = match command(args) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("mmctl eval: {message}");
            2
        }
    };
    std::process::exit(code)
}
