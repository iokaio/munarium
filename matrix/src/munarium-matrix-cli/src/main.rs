// SPDX-License-Identifier: Apache-2.0
//! `mxctl` — the Matrix operator CLI.
//!
//! Hand-rolled argument parsing, no `clap`: the command surface is small, the
//! dependency budget is real (this binary ships in the same distroless image),
//! and the server workspace made the same call for `mmctl`.
//!
//! `mxctl validate` runs locally. Matrix's `/v1/assets/validate` uses the same
//! validators from `munarium-matrix-types` for remote callers.

use munarium_matrix_client::{JobFilter, JournalFilter, MatrixClient, Result as ClientResult};
use munarium_matrix_core::artifact_hash;
use munarium_matrix_types::{parse_asset, validate};
use serde::Serialize;
use std::collections::HashMap;

const DEFAULT_URL: &str = "https://localhost:8180";
const CA_BUNDLE_ENV: &str = "MUNARIUM_MATRIX_CA_BUNDLE_FILE";

const USAGE: &str = r#"mxctl — Munarium Matrix operator CLI

USAGE
  mxctl <command> [args]

COMMANDS
  apply -f <file> [--request-id <id>]  Apply an asset through the API
  validate -f <file> [--remote]       Validate locally or ask Matrix
  export -f <file>           Print a SHA-256 manifest entry for the local YAML
  list <kind> [--all]        datasources | document-sources | contracts | query-documents
                            | metricviews | dataviews | mappings
  info <kind> <name>         Print the applied YAML, verbatim
  journal [--limit N] [--from TIME] [--to TIME] [--asset REF]
          [--request-id ID] [--cursor CURSOR] [--kind KIND] [--source SOURCE]
          [--refusals] [--json]  Journal entries (mgmt token, RFC 3339 timestamps)
  health                     Per-source health
  version [--json]           Server build, role and contract version
  ready                      Matrix readiness
  whoami                     Tenant, roles and journal identity
  config                     Effective configuration (mgmt token)
  queues                     Job counts by queue and state (mgmt token)
  jobs [list] [--queue <queue>] [--kind <kind>] [--state <state>]
              [--source <name>] [--cursor <cursor>] [--limit N]
  jobs get <id>              Job detail (mgmt token)
  reports <queues|activity|refusals|budgets|sync-runs|checkpoints|verifications|drift>
                            activity/refusals: [--hours N]
                            sync-runs/checkpoints: [--source <name>]
                            sync-runs: [--limit N]

  probe <source>             Check source reachability (exit 1 if unreachable)
  introspect <source> [--draft]  Print the visible schema as JSON, or the contract draft as YAML
  verify <contract>          Run a contract's verified questions (exit 3 if any fail)
  verify-view <view> [--kind <metricviews|dataviews>]
                            Verify a view and record its fingerprint (exit 3 if any fail)
  sync <source>              Enqueue a sync run, one job per authorization class
  sync-documents <source>    Enqueue a document-source sync
  document-status <source> --item-id <id>  Last committed upload for a source item
  document-skips <source> [--after <id>] [--limit N]  List skipped items (mgmt token)
  query-documents run <name> --slice <YYYY-MM-DD>  Enqueue a query-document slice
  query-documents slices <name>                    List slice statuses
  reset-document-pass <source>  Restart a stuck enumeration (Matrix mgmt token)
  document-denials list [--after <id>]  List pending denials (Matrix mgmt token)
  document-denials acknowledge <id>    Acknowledge a denial applied in Server
  reconcile <mapping>        Enqueue a reconcile pass

  mappings status <name>                       Promotion state and gate numbers
  mappings history <name> [--limit <n>]        Gate values per run over time, vs the CURRENT thresholds
  mappings promote <name> --decision <id> [--reason <text>]
                                               Let the mapping write canon (gates checked server-side)
  mappings demote <name> --decision <id>       Stop the writes on the next poll
  mappings rollback <name> --decision <id>     Supersede every proposal with its prior value

ENVIRONMENT
  MUNARIUM_MATRIX_URL        Base URL (default https://localhost:8180)
  MUNARIUM_MATRIX_CA_BUNDLE_FILE  Additional PEM trust anchors
  MUNARIUM_MATRIX_TOKEN      Bearer token

EXIT CODES
  0 ok · 1 command failed · 2 usage error · 3 validation findings or a failed
  verified question
"#;

fn main() {
    // Before any TLS: rustls 0.23 refuses to guess a provider when more than
    // one feature is enabled, and this workspace has two. See the function's
    // docs for how a live cycle found it and why compose could not.
    munarium_matrix_adapter::install_crypto_provider();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(run(&args));
    std::process::exit(code);
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1).map(|s| s.as_str())
}

fn has(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

#[derive(Default)]
struct Options<'a>(HashMap<&'a str, &'a str>);

impl<'a> Options<'a> {
    fn parse(args: &'a [String], values: &[&str], switches: &[&str]) -> Result<Self, String> {
        let mut options = HashMap::new();
        let mut args = args.iter().map(String::as_str);
        while let Some(name) = args.next() {
            let value = if values.contains(&name) {
                args.next()
                    .filter(|value| !value.trim().is_empty() && !value.starts_with("--"))
                    .ok_or_else(|| format!("{name} needs a value"))?
            } else if switches.contains(&name) {
                ""
            } else {
                return Err(format!("unexpected argument '{name}'"));
            };
            if options.insert(name, value).is_some() {
                return Err(format!("{name} may only be given once"));
            }
        }
        Ok(Self(options))
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.0.get(name).copied()
    }

    fn number(&self, name: &str, max: u16) -> Result<Option<u16>, String> {
        self.get(name)
            .map(|value| {
                value
                    .parse()
                    .ok()
                    .filter(|n| (1..=max).contains(n))
                    .ok_or_else(|| format!("{name} must be an integer from 1 to {max}"))
            })
            .transpose()
    }
}

fn print_json(value: &impl Serialize) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).expect("response serializes")
    );
}

fn json_result(result: ClientResult<impl Serialize>) -> i32 {
    match result {
        Ok(value) => {
            print_json(&value);
            0
        }
        Err(error) => command_error(error),
    }
}

fn command_error(error: impl std::fmt::Display) -> i32 {
    eprintln!("{error}");
    1
}

fn name_arg<'a>(arg: Option<&'a String>, label: &str) -> Result<&'a str, String> {
    arg.map(String::as_str)
        .filter(|name| {
            !name.is_empty()
                && !name.starts_with('-')
                && !matches!(*name, "." | "..")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
        })
        .ok_or_else(|| format!("expected a valid {label}"))
}

fn matrix_url(lookup: impl FnOnce(&str) -> Option<String>) -> String {
    lookup("MUNARIUM_MATRIX_URL").unwrap_or_else(|| DEFAULT_URL.to_string())
}

fn client() -> Result<MatrixClient, String> {
    let url = matrix_url(|key| std::env::var(key).ok());
    let token = std::env::var("MUNARIUM_MATRIX_TOKEN").ok();
    match std::env::var_os(CA_BUNDLE_ENV) {
        Some(path) => MatrixClient::with_ca_bundle_file(&url, token.as_deref(), path)
            .map_err(|error| format!("{CA_BUNDLE_ENV}: {error}")),
        None => Ok(MatrixClient::new(&url, token.as_deref())),
    }
}

fn kind_path(kind: &str) -> Option<&'static str> {
    match kind {
        "datasources" | "datasource" | "ds" => Some("datasources"),
        "document-sources" | "document-source" => Some("document-sources"),
        "query-documents" | "query-document" => Some("query-documents"),
        "contracts" | "contract" => Some("contracts"),
        "mappings" | "mapping" => Some("mappings"),
        "metricviews" | "metricview" | "mv" => Some("metricviews"),
        "dataviews" | "dataview" | "dv" => Some("dataviews"),
        _ => None,
    }
}

async fn run(args: &[String]) -> i32 {
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        print!("{USAGE}");
        return 2;
    };

    macro_rules! matrix_client {
        () => {
            match client() {
                Ok(client) => client,
                Err(error) => {
                    eprintln!("{error}");
                    return 1;
                }
            }
        };
    }

    macro_rules! argument {
        ($result:expr) => {
            match $result {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("{cmd}: {error}");
                    return 2;
                }
            }
        };
    }

    match cmd {
        "probe" | "introspect" => {
            let source = argument!(name_arg(args.get(1), "data source name"));
            let switches: &[&str] = if cmd == "introspect" {
                &["--draft"]
            } else {
                &[]
            };
            let options = argument!(Options::parse(&args[2..], &[], switches));
            let client = matrix_client!();
            if cmd == "probe" {
                return match client.probe(source).await {
                    Ok(report) => {
                        print_json(&report);
                        i32::from(!report.reachable)
                    }
                    Err(error) => command_error(error),
                };
            }
            if options.get("--draft").is_none() {
                return json_result(client.introspect(source).await);
            }
            match client.introspect_contract_draft(source).await {
                Ok(report) => match report.draft_contract_yaml {
                    Some(yaml) => {
                        print!("{yaml}");
                        0
                    }
                    None => {
                        eprintln!("Matrix returned no contract draft");
                        1
                    }
                },
                Err(error) => command_error(error),
            }
        }
        "ready" | "queues" | "config" | "whoami" => {
            argument!(Options::parse(&args[1..], &[], &[]));
            let client = matrix_client!();
            match cmd {
                "ready" => json_result(client.readyz().await),
                "queues" => json_result(client.report_queues().await),
                "config" => json_result(client.config_effective().await),
                _ => json_result(client.whoami().await),
            }
        }
        "jobs" => {
            let tail = match args.get(1).map(String::as_str) {
                Some("get") => {
                    let id = argument!(name_arg(args.get(2), "job ID"));
                    argument!(Options::parse(&args[3..], &[], &[]));
                    return json_result(matrix_client!().job(id).await);
                }
                Some("list") => &args[2..],
                _ => &args[1..],
            };
            let options = argument!(Options::parse(
                tail,
                &["--queue", "--kind", "--state", "--source", "--cursor", "--limit"],
                &[],
            ));
            let filter = JobFilter {
                queue: options.get("--queue"),
                kind: options.get("--kind"),
                state: options.get("--state"),
                source: options.get("--source"),
                cursor: options.get("--cursor"),
                limit: argument!(options.number("--limit", 200)),
            };
            json_result(matrix_client!().jobs(&filter).await)
        }
        "reports" => {
            let report = argument!(name_arg(args.get(1), "report name"));
            let flags: &[&str] = match report {
                "activity" | "refusals" => &["--hours"],
                "sync-runs" => &["--source", "--limit"],
                "checkpoints" => &["--source"],
                "queues" | "budgets" | "verifications" | "drift" => &[],
                _ => {
                    eprintln!("reports: unknown report '{report}'");
                    return 2;
                }
            };
            let options = argument!(Options::parse(&args[2..], flags, &[]));
            let hours = argument!(options.number("--hours", 720));
            let limit = argument!(options.number("--limit", 200));
            let source = options.get("--source");
            let client = matrix_client!();
            match report {
                "queues" => json_result(client.report_queues().await),
                "activity" => json_result(client.report_activity(hours).await),
                "refusals" => json_result(client.report_refusals(hours).await),
                "budgets" => json_result(client.report_budgets().await),
                "sync-runs" => json_result(client.report_sync_runs(source, limit).await),
                "checkpoints" => json_result(client.report_checkpoints(source).await),
                "verifications" => json_result(client.report_verifications().await),
                "drift" => json_result(client.report_drift().await),
                _ => unreachable!("report name was checked"),
            }
        }
        "document-status" | "document-skips" => {
            let source = argument!(name_arg(args.get(1), "document source name"));
            if cmd == "document-status" {
                let options = argument!(Options::parse(&args[2..], &["--item-id"], &[]));
                let item = argument!(options.get("--item-id").ok_or("--item-id is required"));
                json_result(matrix_client!().document_status(source, item).await)
            } else {
                let options = argument!(Options::parse(&args[2..], &["--after", "--limit"], &[]));
                let limit = argument!(options.number("--limit", 200)).unwrap_or(100);
                json_result(
                    matrix_client!()
                        .document_skips(source, options.get("--after"), limit)
                        .await,
                )
            }
        }
        "query-documents" => {
            let client = matrix_client!();
            match (args.get(1).map(String::as_str), args.get(2)) {
                (Some("run"), Some(name)) => {
                    let Some(slice) = flag(args, "--slice") else {
                        eprintln!("query-documents run needs --slice YYYY-MM-DD");
                        return 2;
                    };
                    match client.run_query_document(name, slice).await {
                        Ok(result) => {
                            println!("{}", result.jobs.join("\n"));
                            0
                        }
                        Err(error) => {
                            eprintln!("{error}");
                            1
                        }
                    }
                }
                (Some("slices"), Some(name)) => match client.query_document_slices(name).await {
                    Ok(result) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&result).expect("slice status serializes")
                        );
                        0
                    }
                    Err(error) => {
                        eprintln!("{error}");
                        1
                    }
                },
                _ => {
                    eprintln!("query-documents needs run <name> --slice <date> or slices <name>");
                    2
                }
            }
        }
        "sync-documents" => {
            let Some(source) = args.get(1) else {
                eprintln!("sync-documents needs a document source name");
                return 2;
            };
            match matrix_client!().sync_documents(source).await {
                Ok(result) => {
                    println!("{}", result.jobs.join("\n"));
                    0
                }
                Err(error) => {
                    eprintln!("{error}");
                    1
                }
            }
        }

        "document-denials" => {
            let client = matrix_client!();
            let result = match args.get(1).map(String::as_str) {
                Some("list") => client
                    .document_denials(flag(args, "--after"), 100)
                    .await
                    .map(|page| serde_json::to_value(page).expect("denial page serializes")),
                Some("acknowledge") if args.len() == 3 => {
                    client.acknowledge_document_denial(&args[2]).await
                }
                _ => {
                    eprintln!("document-denials requires list or acknowledge <id>");
                    return 2;
                }
            };
            match result {
                Ok(value) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).expect("JSON serializes")
                    );
                    0
                }
                Err(error) => {
                    eprintln!("{error}");
                    1
                }
            }
        }

        "reset-document-pass" => {
            let Some(source) = args.get(1) else {
                eprintln!("reset-document-pass needs a document source name");
                return 2;
            };
            match matrix_client!().reset_document_pass(source).await {
                Ok(result) => {
                    println!("{result}");
                    0
                }
                Err(error) => {
                    eprintln!("{error}");
                    1
                }
            }
        }

        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            0
        }

        "validate" | "export" => {
            let switches: &[&str] = if cmd == "validate" {
                &["--remote"]
            } else {
                &[]
            };
            let options = argument!(Options::parse(&args[1..], &["-f", "--file"], switches));
            let Some(path) = options.get("-f").or_else(|| options.get("--file")) else {
                eprintln!("{cmd} needs -f <file>");
                return 2;
            };
            let yaml = match std::fs::read_to_string(path) {
                Ok(yaml) => yaml,
                Err(error) => {
                    eprintln!("{path}: {error}");
                    return 1;
                }
            };
            if cmd == "export" {
                if let Err(error) = parse_asset(&yaml) {
                    eprintln!("parse: {error}");
                    return 3;
                }
                let filename = std::path::Path::new(path).file_name().expect("read a file");
                println!(
                    "{}  {}",
                    artifact_hash(yaml.as_bytes()),
                    filename.to_string_lossy()
                );
                return 0;
            }
            if options.get("--remote").is_some() {
                return match matrix_client!().validate(&yaml).await {
                    Ok(result) => {
                        print_findings(&result.findings);
                        if result.valid {
                            println!("valid");
                            0
                        } else {
                            3
                        }
                    }
                    Err(error) => command_error(error),
                };
            }
            // Local validation by default: an operator editing a file should
            // not need a running server to find a typo.
            let findings = match parse_asset(&yaml) {
                Ok(a) => {
                    println!("{} {}", a.kind(), a.asset_ref());
                    a.validate()
                }
                Err(e) => {
                    eprintln!("parse: {e}");
                    return 3;
                }
            };
            print_findings(&findings);
            if validate::is_valid(&findings) {
                println!("valid");
                0
            } else {
                3
            }
        }

        "apply" => {
            let options = argument!(Options::parse(
                &args[1..],
                &["-f", "--file", "--request-id"],
                &[]
            ));
            let request_id = options.get("--request-id");
            if request_id.is_some_and(|id| !id.bytes().all(|byte| (b' '..=b'~').contains(&byte))) {
                eprintln!("apply: --request-id must contain only printable ASCII");
                return 2;
            }
            let Some(path) = options.get("-f").or_else(|| options.get("--file")) else {
                eprintln!("apply needs -f <file>");
                return 2;
            };
            let yaml = match std::fs::read_to_string(path) {
                Ok(y) => y,
                Err(e) => {
                    eprintln!("{path}: {e}");
                    return 1;
                }
            };
            // Validate locally first so an obviously-bad file never becomes a
            // round trip, then let the server be the authority.
            match parse_asset(&yaml) {
                Ok(a) => {
                    let findings = a.validate();
                    if !validate::is_valid(&findings) {
                        print_findings(&findings);
                        eprintln!("not applied");
                        return 3;
                    }
                }
                Err(e) => {
                    eprintln!("parse: {e}");
                    return 3;
                }
            }
            match matrix_client!()
                .apply_with_request_id(&yaml, request_id)
                .await
            {
                Ok(r) => {
                    println!(
                        "{} {} {}",
                        r.kind,
                        r.asset_ref,
                        if r.unchanged {
                            "(unchanged)"
                        } else {
                            "applied"
                        }
                    );
                    print_findings(&r.findings);
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "verify" => {
            let Some(name) = args.get(1) else {
                eprintln!("verify needs a contract name");
                return 2;
            };
            match matrix_client!().verify(name).await {
                Ok(r) => {
                    for q in &r.questions {
                        println!("{:<6} {}", if q.ok { "ok" } else { "FAIL" }, q.question);
                        for f in &q.failures {
                            println!("       {f}");
                        }
                    }
                    println!("{} passed, {} failed", r.passed, r.failed);
                    // Exit 3, not 1: the command worked and the CONTRACT did
                    // not. A CI step needs to tell those apart.
                    if r.failed == 0 {
                        0
                    } else {
                        3
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "verify-view" => {
            let name = argument!(name_arg(args.get(1), "view name"));
            let options = argument!(Options::parse(&args[2..], &["--kind"], &[]));
            let result = match options.get("--kind") {
                Some("metricviews") => matrix_client!().verify_metric_view(name).await,
                Some("dataviews") => matrix_client!().verify_data_view(name).await,
                None => matrix_client!().verify_view(name).await,
                Some(_) => {
                    eprintln!("verify-view: --kind must be metricviews or dataviews");
                    return 2;
                }
            };
            match result {
                Ok(r) => {
                    for q in &r.questions {
                        println!("{:<6} {}", if q.ok { "ok" } else { "FAIL" }, q.question);
                        for f in &q.failures {
                            println!("       {f}");
                        }
                    }
                    if let Some(fp) = &r.fingerprint {
                        println!("definition {fp}");
                    }
                    println!("{} passed, {} failed", r.passed, r.failed);
                    // Same exit discipline as `verify`: 3 means the VIEW did
                    // not pass, not that the command broke.
                    if r.failed == 0 {
                        0
                    } else {
                        3
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "sync" => {
            let Some(name) = args.get(1) else {
                eprintln!("sync needs a data source name");
                return 2;
            };
            match matrix_client!().sync(name).await {
                Ok(r) => {
                    println!("{}", r.detail);
                    for j in &r.jobs {
                        println!("  {j}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "mappings" => {
            let (Some(sub), Some(name)) = (args.get(1).map(String::as_str), args.get(2)) else {
                eprintln!("mappings needs: status|history|promote|demote|rollback <name>");
                return 2;
            };
            let decision = flag(args, "--decision");
            let need_decision = |what: &str| -> Option<i32> {
                if decision.is_none() {
                    eprintln!(
                        "mappings {what} needs --decision <id>: the operator's record of why"
                    );
                    return Some(2);
                }
                None
            };
            let print_status = |s: &munarium_matrix_types::dto::PromotionStatus| {
                println!(
                    "{}  mode={}  promoted={}{}",
                    s.mapping,
                    s.mode,
                    s.promoted,
                    s.decision_id
                        .as_deref()
                        .map(|d| format!("  decision={d}"))
                        .unwrap_or_default()
                );
                println!("  authority scopes: {}", s.authority_scopes);
                match &s.gates {
                    Some(g) => println!(
                        "  gates (run {}): identity {:.4} (min {:.2})  conformance {:.4} (min {:.2})  observations {}",
                        g.run_id.as_deref().unwrap_or("?"),
                        g.identity_precision,
                        g.min_identity_precision,
                        g.value_conformance,
                        g.min_value_conformance,
                        g.observations
                    ),
                    None => println!("  gates: no completed run yet — run it in shadow first"),
                }
            };
            let result = match sub {
                "status" => matrix_client!().promotion_status(name).await.map(|s| {
                    print_status(&s);
                    0
                }),
                "history" => {
                    let limit = flag(args, "--limit").and_then(|s| s.parse::<i64>().ok());
                    matrix_client!().gate_history(name, limit).await.map(|h| {
                        println!("mapping   {}", h.mapping);
                        println!(
                            "gates     identity >= {:.4}   value >= {:.4}",
                            h.min_identity_precision, h.min_value_conformance
                        );
                        println!(
                            "runs      {} completed, {} would pass the CURRENT thresholds",
                            h.runs.len(),
                            h.passing
                        );
                        if h.runs.is_empty() {
                            println!("
(no completed runs yet — a mapping that has never run measures nothing)");
                            return 0;
                        }
                        println!();
                        println!(
                            "{:<22} {:>7} {:>9} {:>9} {:>9} {:>9}  verdict",
                            "ended", "obs", "identity", "margin", "value", "margin"
                        );
                        for r in &h.runs {
                            println!(
                                "{:<22} {:>7} {:>9.4} {:>+9.4} {:>9.4} {:>+9.4}  {}",
                                r.ended_at.as_deref().unwrap_or("-"),
                                r.observations,
                                r.identity_precision,
                                r.identity_margin,
                                r.value_conformance,
                                r.value_margin,
                                if r.would_pass { "pass" } else { "BLOCKED" }
                            );
                        }
                        // The margin columns are the point. A threshold every
                        // run clears by 0.0004 is doing something very
                        // different from one every run clears by 0.05, and a
                        // pass/fail column cannot tell you which you have.
                        println!(
                            "
Margins are signed distance from the threshold. Small positives are                              near-misses;
negatives are what the threshold actually blocked. Change                              the threshold with
MUNARIUM_MATRIX_PROMOTION_MIN_IDENTITY_PRECISION /                              _MIN_VALUE_CONFORMANCE and re-run
this command to see which past runs                              the new number would admit."
                        );
                        0
                    })
                }
                "promote" => {
                    if let Some(code) = need_decision("promote") {
                        return code;
                    }
                    matrix_client!()
                        .promote(name, decision.unwrap(), flag(args, "--reason"))
                        .await
                        .map(|s| {
                            print_status(&s);
                            0
                        })
                }
                "demote" => {
                    if let Some(code) = need_decision("demote") {
                        return code;
                    }
                    matrix_client!()
                        .demote(name, decision.unwrap())
                        .await
                        .map(|s| {
                            print_status(&s);
                            0
                        })
                }
                "rollback" => {
                    if let Some(code) = need_decision("rollback") {
                        return code;
                    }
                    matrix_client!().rollback(name, decision.unwrap()).await.map(|r| {
                        println!(
                            "{}: superseded {}  skipped (no prior value) {}  already rolled back {}  disputed {}",
                            r.mapping, r.superseded, r.skipped_no_prior, r.already_rolled_back, r.disputed
                        );
                        0
                    })
                }
                other => {
                    eprintln!("unknown mappings subcommand '{other}' (status|history|promote|demote|rollback)");
                    return 2;
                }
            };
            match result {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "reconcile" => {
            let Some(name) = args.get(1) else {
                eprintln!("reconcile needs a mapping name");
                return 2;
            };
            match matrix_client!().reconcile(name).await {
                Ok(r) => {
                    println!("{}", r.detail);
                    for j in &r.jobs {
                        println!("  {j}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "list" => {
            let Some(kind) = args.get(1).and_then(|k| kind_path(k)) else {
                eprintln!(
                    "list needs a kind: datasources | document-sources | contracts | mappings"
                );
                return 2;
            };
            match matrix_client!().list(kind, has(args, "--all")).await {
                Ok(r) => {
                    if r.assets.is_empty() {
                        println!("(none)");
                    }
                    for a in r.assets {
                        println!(
                            "{:<28} {:<16} {}",
                            a.asset_ref,
                            a.kind,
                            a.source.unwrap_or_default()
                        );
                    }
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "info" => {
            let (Some(kind), Some(name)) = (args.get(1).and_then(|k| kind_path(k)), args.get(2))
            else {
                eprintln!("info needs a kind and a name");
                return 2;
            };
            match matrix_client!().get_yaml(kind, name).await {
                Ok(y) => {
                    print!("{y}");
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "journal" => {
            let options = argument!(Options::parse(
                &args[1..],
                &[
                    "--limit",
                    "--kind",
                    "--source",
                    "--from",
                    "--to",
                    "--asset",
                    "--request-id",
                    "--cursor",
                ],
                &["--refusals", "--json"],
            ));
            let filter = JournalFilter {
                limit: Some(
                    argument!(options.number("--limit", 500))
                        .unwrap_or(20)
                        .into(),
                ),
                kind: options.get("--kind"),
                source: options.get("--source"),
                refusals: options.get("--refusals").map(|_| true),
                from: options.get("--from"),
                to: options.get("--to"),
                asset: options.get("--asset"),
                request_id: options.get("--request-id"),
                cursor: options.get("--cursor"),
            };
            let result = matrix_client!().journal_page(&filter).await;
            if options.get("--json").is_some() {
                return json_result(result);
            }
            match result {
                Ok(r) => {
                    for e in r.entries {
                        println!(
                            "{}  {:<10} {:<9} {}{}",
                            e.created_at,
                            e.kind,
                            e.outcome,
                            e.asset_ref.or(e.source).unwrap_or_default(),
                            e.refusal_code
                                .map(|c| format!("  [{c}]"))
                                .unwrap_or_default()
                        );
                    }
                    if let Some(cursor) = r.next_before {
                        println!("Next page: --cursor {cursor}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }

        "health" => match matrix_client!().healthdata().await {
            Ok(r) => {
                for s in r.sources {
                    println!(
                        "{:<24} {:<10} {}",
                        s.source,
                        if s.reachable { "ok" } else { "unreachable" },
                        s.detail.unwrap_or_default()
                    );
                }
                if r.healthy {
                    0
                } else {
                    1
                }
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },

        "version" if args.get(1).is_some_and(|arg| arg == "--json") => {
            argument!(Options::parse(&args[1..], &[], &["--json"]));
            json_result(matrix_client!().version().await)
        }
        "version" => match matrix_client!().version().await {
            Ok(v) => {
                println!(
                    "matrix {} (role {}, contract {}, target server {})",
                    v.version, v.role, v.contract_version, v.target_server_version
                );
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },

        other => {
            eprintln!("unknown command '{other}'\n");
            print!("{USAGE}");
            2
        }
    }
}

fn print_findings(findings: &[validate::Finding]) {
    for f in findings {
        let severity = if validate::is_error(f) {
            "error"
        } else {
            "note "
        };
        println!("  {severity} {:<38} {}", f.code, f.message);
        match f.line {
            Some(line) => println!("         line {line} {}", f.path),
            None if !f.path.is_empty() => println!("         at {}", f.path),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn journal_cursor_requires_a_value() {
        assert_eq!(run(&["journal".into(), "--cursor".into()]).await, 2);
    }

    #[tokio::test]
    async fn journal_rejects_invalid_limits() {
        for value in ["0", "501", "bad"] {
            assert_eq!(
                run(&["journal".into(), "--limit".into(), value.into()]).await,
                2
            );
        }
    }

    #[test]
    fn matrix_url_defaults_to_https_and_honors_an_explicit_http_url() {
        assert_eq!(matrix_url(|_| None), "https://localhost:8180");
        assert_eq!(
            matrix_url(|key| {
                assert_eq!(key, "MUNARIUM_MATRIX_URL");
                Some("http://localhost:8080".into())
            }),
            "http://localhost:8080"
        );
    }

    #[tokio::test]
    async fn query_documents_require_a_slice_and_are_a_registry_kind() {
        assert_eq!(kind_path("query-documents"), Some("query-documents"));
        assert_eq!(
            run(&["query-documents".into(), "run".into(), "report".into()]).await,
            2
        );
    }

    #[tokio::test]
    async fn fallback_commands_reject_invalid_arguments_before_connecting() {
        for args in [
            &["probe"][..],
            &["probe", "-- draft"],
            &["introspect", "crm", "--draft", "contract"],
            &["introspect", "crm/../other", "--draft"],
            &["jobs", "list", "--source", "--state", "queued"],
            &["jobs", "get"],
            &["jobs", "--limit", "201"],
            &["reports"],
            &["reports", "activity", "--hours", "0"],
            &["reports", "drift", "--hours", "24"],
            &["config", "--tenant", "other"],
            &["apply", "-f", "draft.yaml", "--request-id"],
            &["apply", "-f", "draft.yaml", "--request-id", "bad\nheader"],
            &[
                "apply",
                "-f",
                "draft.yaml",
                "--via",
                "server-console-shared",
            ],
            &["document-status", "files"],
            &["verify-view", "pipeline", "--kind", "contract"],
        ] {
            let strings = args.iter().map(|arg| (*arg).into()).collect::<Vec<_>>();
            assert_eq!(run(&strings).await, 2, "{args:?}");
        }
    }
}
