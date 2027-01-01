// SPDX-License-Identifier: Apache-2.0
//! A plan exists before session creation. A durable start marker precedes every
//! turn POST. Only an ordinal with neither a marker nor a row can spend.
use super::{
    grade, questions,
    records::{digest, save, seal, verified},
    report, required,
    server::{self, Server},
    Result,
};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Instant};

fn exists(path: &Path) -> Result<bool> {
    path.try_exists()
        .map_err(|_| "cannot inspect run records".into())
}

fn settings(
    book: &str,
    args: &[String],
    n: u64,
    previous: Option<&Value>,
) -> Result<(Value, Option<String>)> {
    if !book
        .rsplit_once('@')
        .is_some_and(|(name, v)| !name.is_empty() && v.parse::<u32>().is_ok())
    {
        return Err("expected runbook name@version".into());
    }
    let mut limit = None;
    let mut extra = None;
    let mut passages = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut number = || {
            args.next()
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or("expected unsigned calls limit")
        };
        match arg.as_str() {
            "--max-calls" if limit.is_none() => limit = Some(number()?),
            "--extra-calls-per-turn" if extra.is_none() => extra = Some(number()?),
            "--passages" if !passages => passages = true,
            _ => return Err("invalid or repeated evaluation option".into()),
        }
    }
    let extra = extra
        .ok_or("require --extra-calls-per-turn for externally bounded support and other calls")?;
    let max = limit.ok_or("require --max-calls covering every planned call")?;
    let (logical, preflight_error) = if let Some(previous) = previous {
        (previous["logical_calls"].as_u64(), None)
    } else {
        match Server::new()?.plan(book) {
            Ok(logical) => (Some(logical), None),
            // Keep the input limits, but never freeze a guessed call count.
            Err(error) => (None, Some(error)),
        }
    };
    let bound = logical
        .map(|calls| check_bound(calls, max, extra, n))
        .transpose()?;
    let settings = json!({
        "runbook":book,"max_calls":max,"bound":bound,"logical_calls":logical,
        "extra_calls_per_turn":extra,"passages":passages,
        "thresholds":{"grading":"all QA1 checks pass","statement_support":"unknown"},
        "endpoint":digest(&json!(crate::base())),
        "caller":digest(&json!(std::env::var("MUNARIUMCTL_UID").unwrap_or_else(|_|"mmctl".into())))
    });
    Ok((settings, preflight_error))
}

fn check_bound(logical: u64, max: u64, extra: u64, n: u64) -> Result<u64> {
    let bound = logical
        .checked_mul(3)
        .and_then(|v| v.checked_add(extra))
        .and_then(|v| v.checked_mul(n))
        .ok_or("calls overflow")?;
    eprintln!("Up to {bound} model calls: {n} questions × ({logical} logical calls × 3 attempts + {extra} externally bounded extra calls including statement support).");
    if max < bound {
        return Err("require --max-calls covering every planned call".into());
    }
    Ok(bound)
}

fn unexecuted(case: &Value) -> Value {
    json!({"id":case["id"],"status":"unexecuted","reason":"not started"})
}

fn load(dir: &Path, plan: &Value, cases: &[Value]) -> Result<(Value, Vec<Value>)> {
    let path = dir.join("manifest.json");
    let manifest = if exists(&path)? {
        let v = verified(path, "manifest")?;
        if v["plan"] != *plan {
            return Err("manifest does not match plan".into());
        }
        v
    } else {
        Value::Null
    };
    let mut rows = vec![];
    for (i, case) in cases.iter().enumerate() {
        let file = dir.join(format!("{i}.json"));
        let marker = dir.join(format!("{i}.started"));
        let started = exists(&marker)?;
        if started {
            let mark = verified(marker, "start")?;
            if manifest.is_null() || mark["manifest"] != manifest["id"] || mark["ordinal"] != i {
                return Err("start marker mismatch".into());
            }
        }
        let row = if exists(&file)? {
            let record = verified(file, "outcome")?;
            if record["plan"] != plan["id"]
                || record["row"]["id"] != case["id"]
                || record["started"] != started
                || (started && record["manifest"] != manifest["id"])
            {
                return Err("outcome does not match run".into());
            }
            record["row"].clone()
        } else if started {
            json!({"id":case["id"],"status":"interrupted","reason":"started without a saved outcome"})
        } else {
            unexecuted(case)
        };
        rows.push(row);
    }
    Ok((manifest, rows))
}

fn store(dir: &Path, i: usize, plan: &Value, manifest: &Value, row: &Value) -> Result<()> {
    save(
        dir.join(format!("{i}.json")),
        &seal(
            json!({"schema_version":1,"kind":"outcome","ordinal":i,"plan":plan["id"],
        "manifest":manifest["id"],"started":true,"row":row}),
        ),
    )
}

// A pre-start stop describes this snapshot only. No outcome is written
// until the start marker has been saved and a turn attempted.
fn pause(rows: &mut [Value], reason: String) -> String {
    if let Some(row) = rows.iter_mut().find(|r| r["status"] == "unexecuted") {
        row["reason"] = json!(reason);
    }
    reason
}

fn execute(
    dir: &Path,
    plan: &Value,
    manifest: &mut Value,
    cases: &[Value],
    rows: &mut [Value],
) -> Result<String> {
    let client = Server::new()?;
    let settings = &plan["settings"];
    let book = required(&settings["runbook"])?;
    // If the initial metadata read failed, resume has to establish the
    // bound before opening any session. A later resume uses the frozen pins.
    let logical = if let Some(calls) = settings["logical_calls"].as_u64() {
        calls
    } else {
        let calls = match manifest["pins"]["logical_calls"].as_u64() {
            Some(n) => n,
            None => match client.plan(book) {
                Ok(n) => n,
                Err(e) => return Ok(pause(rows, e)),
            },
        };
        check_bound(
            calls,
            settings["max_calls"].as_u64().ok_or("missing call limit")?,
            settings["extra_calls_per_turn"]
                .as_u64()
                .ok_or("missing extra calls")?,
            cases.len() as u64,
        )?;
        calls
    };
    for (i, case) in cases.iter().enumerate() {
        if rows[i]["status"] != "unexecuted" {
            continue;
        }
        let session = match client.session(book) {
            Ok(s) => s,
            Err(e) => return Ok(pause(rows, e)),
        };
        let pins = match client.pins(book, &session) {
            Ok(v) => v,
            Err(e) => return Ok(pause(rows, e)),
        };
        if pins["logical_calls"].as_u64().ok_or("missing call bound")? > logical {
            return Ok("model call bound changed before question".into());
        }
        if manifest.is_null() {
            *manifest = seal(json!({"schema_version":1,"kind":"manifest","plan":plan,"pins":pins}));
            save(dir.join("manifest.json"), manifest)?;
        } else if manifest["pins"] != pins {
            return Ok("pins changed before question".into());
        }
        save(
            dir.join(format!("{i}.started")),
            &seal(json!({"schema_version":1,"kind":"start","manifest":manifest["id"],"ordinal":i})),
        )?;
        eprintln!("Question {} of {}", i + 1, cases.len());
        let start = Instant::now();
        let raw = client.turn(&session, required(&case["ask"])?);
        let elapsed = start.elapsed().as_millis();
        let mut stop = String::new();
        let mut row = match raw {
            Ok(raw) => match server::project(
                &session,
                &pins,
                &raw,
                case,
                plan["settings"]["passages"] == true,
            ) {
                Ok(row) => row,
                Err(e) => {
                    if e.contains("changed") {
                        stop = e.clone();
                    }
                    json!({"id":case["id"],"status":"failed","reason":e})
                }
            },
            Err(e) => {
                let status = if e == "statement-support-refused" {
                    "abstained"
                } else if e.starts_with("HTTP ") && !matches!(e.as_str(), "HTTP 401" | "HTTP 403") {
                    "failed"
                } else {
                    stop = e.clone();
                    "interrupted"
                };
                json!({"id":case["id"],"status":status,"reason":e})
            }
        };
        row["elapsed_ms"] = json!(elapsed);
        if row["reason"] == "statement-support-refused" && row["turn"].is_null() {
            row["score"] = grade::score(case, &row)?;
        }
        match client.pins(book, &session) {
            Ok(after) if after == pins => row["pins_checked"] = json!(true),
            Ok(_) => {
                stop = "pins changed after question".into();
                row["pins_checked"] = json!(false);
            }
            Err(e) => {
                if stop.is_empty() {
                    stop = e;
                }
                row["pins_checked"] = json!(false);
            }
        }
        if !stop.is_empty() {
            row["stop"] = json!(stop);
        }
        store(dir, i, plan, manifest, &row)?;
        rows[i] = row;
        if !stop.is_empty() {
            return Ok(stop);
        }
    }
    Ok(String::new())
}

pub(super) fn run(
    set: &Value,
    output: &str,
    invocation: Option<(&str, &[String], bool)>,
) -> Result<Value> {
    let cases = questions(set, true)?;
    let dir = Path::new(output);
    let plan_path = dir.join("plan.json");
    let path = dir.join("result.json");
    let (settings, preflight_error) = match invocation {
        Some((book, args, resume)) => {
            let previous = if resume {
                Some(verified(&plan_path, "plan")?)
            } else {
                if exists(dir)? {
                    return Err("run directory must be new".into());
                }
                None
            };
            let (value, error) = settings(
                book,
                args,
                cases.len() as u64,
                previous.as_ref().map(|p| &p["settings"]),
            )?;
            (Some(value), error)
        }
        None => (None, None),
    };
    if matches!(invocation, Some((_, _, false))) {
        fs::create_dir(dir).map_err(|_| "run directory must be new")?;
        let plan = seal(
            json!({"kind":"plan","schema_version":1,"run_id":uuid::Uuid::new_v4().to_string(),
            "questions":digest(set),"settings":settings,"started_unix":std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).map_err(|_|"invalid clock")?.as_secs()}),
        );
        fs::File::create_new(dir.join("run.lock")).map_err(|_| "cannot create lock")?;
        save(&plan_path, &plan)?;
    }
    let lock = fs::File::open(dir.join("run.lock")).map_err(|_| "missing run plan")?;
    lock.try_lock().map_err(|_| "run is busy")?;
    let plan = verified(&plan_path, "plan")?;
    if plan["questions"] != digest(set) || settings.as_ref().is_some_and(|s| s != &plan["settings"])
    {
        return Err("question set or settings changed".into());
    }
    if exists(&path)? {
        let result = verified(&path, "result")?;
        if result["plan"] != plan {
            return Err("result belongs to another run".into());
        }
        return Ok(result);
    }
    let (mut manifest, mut rows) = load(dir, &plan, cases)?;
    let changed = rows
        .iter()
        .filter_map(|r| r["stop"].as_str())
        .find(|s| s.contains("changed"))
        .map(str::to_owned);
    let stop = if let Some(e) = preflight_error {
        pause(&mut rows, e)
    } else if let Some(changed) = changed {
        changed
    } else if invocation.is_some() {
        execute(dir, &plan, &mut manifest, cases, &mut rows)?
    } else {
        "offline snapshot".into()
    };
    let result = report::build(&plan, &manifest, cases, &mut rows, &stop)?;
    if invocation.is_some() {
        if result["stop"]
            .as_str()
            .is_some_and(|s| s.contains("changed"))
            || rows.iter().all(|r| r["status"] != "unexecuted")
        {
            save(path, &result)?;
        } else {
            save(
                dir.join(format!("snapshot-{}.json", uuid::Uuid::new_v4())),
                &result,
            )?;
        }
    }
    Ok(result)
}
