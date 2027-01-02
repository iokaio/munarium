// SPDX-License-Identifier: Apache-2.0
//! Run with cargo test --release -p engine --test trial on Linux.
//! Each case executes in a fresh child. No program, table or result is logged.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    trial::main();
}

#[cfg(target_os = "linux")]
mod trial {
    mod isolation;
    mod large;
    mod limits;
    mod wide;
    use engine::*;
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};
    use std::time::Instant;

    fn cases() -> Vec<Value> {
        let mut cases = serde_json::from_str(include_str!("cases.json")).unwrap();
        limits::extend(&mut cases);
        wide::extend(&mut cases);
        large::extend(&mut cases);
        cases
    }

    fn request(case: &Value) -> Input {
        let program = case["program"].as_str().unwrap().to_owned();
        let table = case["table"].as_str().unwrap().as_bytes().to_vec();
        Input {
            artifact_sha256: Sha256::digest(&table).into(),
            program_sha256: Sha256::digest(program.as_bytes()).into(),
            table,
            program,
            expected_rows: case["expected_rows"].as_u64(),
            columns: case["columns"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| Column {
                    name: name.as_str().unwrap().into(),
                    nullable: true,
                })
                .collect(),
            limits: Limits::default(),
        }
    }

    fn matches(expected: &Value, actual: &str) -> bool {
        expected == actual
            || expected
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == actual))
    }

    /// The large setting has its own cases, which use the same fixtures.
    fn setting(name: &str) -> (&'static Profile, &str) {
        match name.strip_prefix("large ") {
            Some(rest) => (&LARGE, rest),
            None => (&STANDARD, name),
        }
    }

    fn child(index: usize) -> bool {
        let start = Instant::now();
        let case = &cases()[index];
        let (profile, name) = setting(case["name"].as_str().unwrap());
        if prepare_process(profile).is_err() {
            println!("process preparation failed");
            return false;
        }
        let example = name == "worked example";
        if example {
            isolation::check(profile);
            // The parent inspects all threads before the first input is read.
            println!("ready");
            std::io::stdout().flush().unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
        }
        let mut input = request(case);
        let want = if name.starts_with("columns ") {
            &wide::setup(name, profile, &mut input)
        } else {
            &case["want"]
        };
        limits::adjust(name, profile, &mut input);
        if example {
            assert_eq!(
                format!("{:x}", Sha256::digest(input.program.as_bytes())),
                "60cd22e058d3d4824fea2f9608807111ccd8b2bc2a315f8e8bc7794bd05e1f42"
            );
        }
        let budget = BASE_FUEL + FUEL_PER_BYTE * input.table.len() as u64;
        let out = run(input);
        let fuel_ok = match name {
            "full loop" | "full copy" | "full strings" | "full reads" | "full division"
            | "full bulk" | "full sort" | "work: endless" => out.fuel_used == budget,
            n if n.starts_with("full group") || n.starts_with("full analysis") => {
                out.fuel_used * 3 <= budget
            }
            n if n.starts_with("columns ") => out.fuel_used * wide::reserve(n) <= budget * 100,
            "full epoch" => out.fuel_used > 0 && out.fuel_used < budget,
            "bulk fill" | "bulk copy" => out.fuel_used >= 60_000_000,
            _ => true,
        };
        assert_eq!(profile.sandbox_bytes, out.peak_memory_bytes);
        let (pass, kind) = match out.result {
            Ok(bytes) => {
                let good = want["ok"].as_str().is_some_and(|s| bytes == s.as_bytes());
                if example {
                    assert_eq!(
                        format!("{:x}", Sha256::digest(&bytes)),
                        "9ac0f744d6c1fa30f0f12cf395a0c9dd6be5ef4f2c0b6ab4b6189e689fccd336"
                    );
                    assert_eq!(out.rows_read, 4);
                }
                (good, "success".into())
            }
            Err(f) => {
                let kind = format!("{:?}", f.kind);
                let limit = f.limit.map(Limit::as_str).unwrap_or("");
                let pass = matches(&want["kind"], &kind)
                    && (want["limit"].is_null() || matches(&want["limit"], limit))
                    && (want["reason"].is_null()
                        || want["reason"].as_str() == f.reason.map(Reason::as_str))
                    && (want["line"].is_null() || want["line"].as_u64() == f.line.map(u64::from))
                    && (want["line"].is_null() || f.column.is_some_and(|n| n > 0))
                    && want["message"]
                        .as_str()
                        .is_none_or(|s| f.message.contains(s))
                    && !f.message.is_empty()
                    && f.message.len() <= 1024
                    && !f.message.contains('\n');
                (pass, format!("{kind} {limit} {:?} {:?}", f.line, f.column))
            }
        };
        let pass = pass && fuel_ok;
        println!(
            "{} {kind} fuel={} linear={} rows={} ms={}",
            if pass { "pass" } else { "FAIL" },
            out.fuel_used,
            out.peak_memory_bytes,
            out.rows_read,
            start.elapsed().as_millis()
        );
        // Keep the process alive until its parent has read this image's VmHWM.
        std::io::stdout().flush().unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
        pass
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).is_some_and(|s| s == "child") {
            std::process::exit(if child(args[2].parse().unwrap()) {
                0
            } else {
                1
            });
        }
        if args.get(1).is_some_and(|s| s == "fail") {
            return isolation::fail(&args[2]);
        }
        if args.get(1).is_some_and(|s| s == "policy-failures") {
            isolation::check_failures();
            println!("native policy failure cases passed");
            return;
        }
        if args.len() == 1 {
            isolation::check_failures();
        }
        assert!(matches!(
            run(request(&cases()[0])).result,
            Err(Failure {
                kind: FailureKind::ComputeUnavailable,
                ..
            })
        ));
        let mut failed = 0;
        let mut tested = 0;
        for (i, c) in cases().iter().enumerate() {
            let name = c["name"].as_str().unwrap();
            // The cases of the large setting need a larger container. They run
            // only if the filter begins with its name. A second argument
            // leaves cases out.
            let filter = args.get(1).map_or("", String::as_str);
            let (profile, case) = setting(name);
            if !name.contains(filter)
                || (*profile == LARGE) != filter.starts_with("large")
                || args.get(2).is_some_and(|skip| name.contains(skip))
            {
                continue;
            }
            tested += 1;
            let mut process = Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .args(["child", &i.to_string()])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            let mut output = BufReader::new(process.stdout.take().unwrap());
            if case == "worked example" {
                output.read_line(&mut line).unwrap();
                if line == "ready\n" {
                    isolation::check_threads(process.id());
                    process.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
                }
                line.clear();
            }
            output.read_line(&mut line).unwrap();
            // getrusage and wait4 can both include the pre-exec peak.
            let peak = std::fs::read_to_string(format!("/proc/{}/status", process.id()))
                .ok()
                .and_then(|status| {
                    status.lines().find_map(|line| {
                        line.strip_prefix("VmHWM:")?
                            .split_whitespace()
                            .next()?
                            .parse::<u64>()
                            .ok()
                    })
                })
                .unwrap_or_default()
                * 1024;
            let _ = process.stdin.take().unwrap().write_all(&[1]);
            let status = process.wait().unwrap();
            println!("{name} {status} {} peak={peak}", line.trim());
            if !status.success() || !(profile.sandbox_bytes..=profile.process_bytes).contains(&peak)
            {
                failed += 1;
            }
        }
        assert!(tested > 0);
        assert_eq!(failed, 0);
    }
}
