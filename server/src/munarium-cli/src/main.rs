// SPDX-License-Identifier: Apache-2.0
//! mmctl — the operator CLI. Deliberately std-arg-parsed and thin:
//! every operation is one REST call, so anything mmctl does, CI can do
//! with curl.
//!
//!   mmctl apply -f <file.yaml>       # kind-routed (parsed): Shape | ProviderConfig | Runbook | ChronologyRules
//!   mmctl run <runbook> [--version-id V] [--watch]
//!   mmctl approve <run-id> <step-ordinal>
//!   mmctl get run <run-id>
//!   mmctl inference status|probe <endpoint>  (mgmt token; probe spends budget)
//!   mmctl runbook list|info <name>|validate -f <file.yaml> [--suggest]
//!   mmctl author patterns|pattern <id>|new|list|show|answer|validate|assist|export
//!   mmctl bundle apply -f <bundle.json> [--dir <dir>]   (hash-verified prod deploy)
//!   mmctl bulk upload --dir <dir> [--prefix <p/>] [--label L] [--resume <bulk-id>]
//!   mmctl bulk status <bulk-id> [--needed] | bulk complete <bulk-id>
//!   mmctl token issue <uid> <level> <scopes,csv> [compartments,csv]   (mgmt token)
//!   mmctl datastore status|verify|rebuild <index-version-id> | backfill <collection-id> | bind <v> <slot> <artifact>
//!                                    (derived-index artifacts; exit 3 = failed verify / incomplete scope)
//!   mmctl matrix version|apply|validate|introspect|probe|verify|sync|reconcile|journal
//!                                    (forwarded to Munarium Matrix; see matrix.rs)
//!
//! Env: MUNARIUMCTL_URL (default https://localhost:8080), MUNARIUMCTL_TOKEN,
//!      MUNARIUMCTL_UID (the uid contract; default "mmctl"),
//!      MUNARIUMCTL_CA_BUNDLE_FILE (PEM trust anchors added to the built-in
//!      public roots, for a generated or corporate CA; `mmctl matrix` uses it
//!      too). Certificates are always verified: there is no option to skip it.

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

mod eval;
mod matrix;

use std::time::Duration;

/// Server's default address. 1.6.0: Server serves HTTPS by default.
const DEFAULT_URL: &str = "https://localhost:8080";

/// The environment line of the usage text.
fn env_help() -> String {
    format!(
        "env: MUNARIUMCTL_URL (default {DEFAULT_URL}), MUNARIUMCTL_TOKEN, MUNARIUMCTL_UID, \
         {CA_BUNDLE} (extra trust anchors, PEM)"
    )
}

fn base() -> String {
    std::env::var("MUNARIUMCTL_URL").unwrap_or_else(|_| DEFAULT_URL.into())
}

/// The setting that names extra trust anchors, for Server and for Matrix.
const CA_BUNDLE: &str = "MUNARIUMCTL_CA_BUNDLE_FILE";

/// The HTTP client for Server and Matrix: the built-in public roots plus
/// the PEM bundle at `bundle`, when one is named. A bundle that is named but
/// missing, unreadable or empty is an error, never a silent fallback to the
/// built-in roots alone. Verification of the chain and the host name is
/// never turned off.
pub(crate) fn http_client(bundle: Option<&str>) -> Result<reqwest::blocking::Client, String> {
    http_builder(bundle)?
        .build()
        .map_err(|e| format!("could not build the HTTP client: {e}"))
}

fn http_builder(bundle: Option<&str>) -> Result<reqwest::blocking::ClientBuilder, String> {
    let mut builder = reqwest::blocking::Client::builder().timeout(Duration::from_secs(600));
    if let Some(path) = bundle {
        let pem = std::fs::read(path).map_err(|e| format!("{CA_BUNDLE} {path}: {e}"))?;
        let roots = reqwest::Certificate::from_pem_bundle(&pem)
            .map_err(|e| format!("{CA_BUNDLE} {path}: not a PEM certificate bundle: {e}"))?;
        if roots.is_empty() {
            return Err(format!("{CA_BUNDLE} {path}: holds no certificate"));
        }
        for root in roots {
            builder = builder.add_root_certificate(root);
        }
    }
    Ok(builder)
}

/// `MUNARIUMCTL_CA_BUNDLE_FILE`, when set to a non-empty value.
pub(crate) fn ca_bundle_setting() -> Option<String> {
    std::env::var(CA_BUNDLE)
        .ok()
        .filter(|v| !v.trim().is_empty())
}

fn client() -> reqwest::blocking::Client {
    http_client(ca_bundle_setting().as_deref()).unwrap_or_else(|e| die(&e))
}

fn auth(rb: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
    let rb = match std::env::var("MUNARIUMCTL_TOKEN") {
        Ok(t) => rb.bearer_auth(t),
        Err(_) => rb,
    };
    let uid = std::env::var("MUNARIUMCTL_UID").unwrap_or_else(|_| "mmctl".into());
    rb.header("idempotency-key", uuid::Uuid::new_v4().to_string())
        .header("x-munarium-uid", uid)
}

fn die(msg: &str) -> ! {
    eprintln!("mmctl: {msg}");
    std::process::exit(1);
}

/// A response body for the terminal. Rendering a `serde_json::Value` does not
/// fail in practice; if it ever did, the operator gets an error and exit 1,
/// never an empty line that looks like an empty answer (P15/R32).
fn pretty(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v)
        .unwrap_or_else(|e| die(&format!("could not render the response: {e}")))
}

fn check(resp: reqwest::blocking::Response) -> serde_json::Value {
    let status = resp.status();
    let body: serde_json::Value = resp.json().unwrap_or_default();
    if !status.is_success() {
        die(&format!(
            "{status}: {}",
            body["detail"].as_str().unwrap_or(&body.to_string())
        ));
    }
    body
}

fn inference_request(
    base: &str,
    command: &str,
    endpoint: &str,
) -> Result<(reqwest::Method, reqwest::Url), String> {
    let (method, route) = match command {
        "status" => (reqwest::Method::GET, "inference-status"),
        "probe" => (reqwest::Method::POST, "inference-probe"),
        _ => return Err("usage: mmctl inference status|probe <endpoint>".into()),
    };
    let mut url = reqwest::Url::parse(base).map_err(|_| "Invalid MUNARIUMCTL_URL")?;
    url.path_segments_mut()
        .map_err(|_| "MUNARIUMCTL_URL must have an HTTP(S) base")?
        .pop_if_empty()
        .extend(["v1", "providers", endpoint, route]);
    Ok((method, url))
}

fn collection_url(base: &str, id: &str, suffix: &[&str]) -> Result<reqwest::Url, &'static str> {
    let mut url = reqwest::Url::parse(base).map_err(|_| "Invalid MUNARIUMCTL_URL")?;
    url.path_segments_mut()
        .map_err(|_| "MUNARIUMCTL_URL must have an HTTP(S) base")?
        .pop_if_empty()
        .extend(["v1", "collections", id])
        .extend(suffix);
    Ok(url)
}

fn request_file(path: &str) -> serde_json::Value {
    let body = std::fs::read(path).unwrap_or_else(|e| die(&format!("read {path}: {e}")));
    serde_json::from_slice(&body).unwrap_or_else(|e| die(&format!("invalid JSON in {path}: {e}")))
}

fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// Media type by extension for `bulk upload`. Unknown extensions upload as
/// octet-stream — collections binding on mediaTypes simply won't match them.
fn media_type_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "md" => "text/markdown",
        "txt" => "text/plain",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "yaml" | "yml" => "text/yaml",
        "csv" => "text/csv",
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        _ => "application/octet-stream",
    }
}

/// The bundle's manifest contract: sha256 over the byte-sorted
/// "path\0hash\n" lines (munarium-authoring/src/bundle.rs).
fn manifest_hash(hashes: &std::collections::BTreeMap<String, String>) -> String {
    let mut buf = String::new();
    for (path, hash) in hashes {
        buf.push_str(path);
        buf.push('\0');
        buf.push_str(hash);
        buf.push('\n');
    }
    sha256_hex(buf.as_bytes())
}

/// Client-side bundle verification: per-file hashes + the manifest hash.
/// `files` maps path -> yaml (from the bundle or re-read from disk).
fn verify_bundle_files(
    bundle: &serde_json::Value,
    files: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let declared: std::collections::BTreeMap<String, String> = bundle["hashes"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    if declared.len() != files.len() {
        return Err("bundle hashes and files disagree on the file set".into());
    }
    for (path, yaml) in files {
        let actual = sha256_hex(yaml.as_bytes());
        match declared.get(path) {
            Some(d) if *d == actual => {}
            _ => {
                return Err(format!(
                "'{path}' does not match its declared hash — bundle content drifted since export"
            ))
            }
        }
    }
    if manifest_hash(&declared) != bundle["manifest_hash"].as_str().unwrap_or_default() {
        return Err("manifest_hash does not match the declared hashes".into());
    }
    Ok(())
}

/// LF-normalize file content read from disk before hashing or POSTing.
/// The server emits LF and bundle hashes are defined over those bytes; on
/// Windows, git autocrlf rewrites a checked-out export to CRLF, and a
/// deploy refused over line endings would be a false alarm, not integrity.
fn read_normalized(path: &std::path::Path) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.replace("\r\n", "\n"))
        .unwrap_or_else(|e| die(&format!("read {}: {e}", path.display())))
}

/// Bundle file paths are joined under a target directory, so they must be
/// clean relative paths — no traversal, no absolute roots, no drive letters.
fn safe_rel_path(p: &str) -> bool {
    !p.is_empty()
        && !p.starts_with('/')
        && !p.contains('\\')
        && !p.contains(':')
        && !p.split('/').any(|seg| seg == ".." || seg.is_empty())
}

/// Parsed `kind:` for routing — never substring-sniffed: a runbook whose
/// completion template mentions "kind: Shape" must not be posted to
/// /v1/shapes.
fn yaml_kind(yaml: &str) -> String {
    serde_saphyr::from_str_with_options::<serde_json::Value>(yaml, serde_saphyr::options! { merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary, with_snippet: false })
        .ok()
        .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(String::from))
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("inference") if args.len() == 4 => {
            let id = &args[2];
            let (method, url, payload) = match args[1].as_str() {
                "bind" => (
                    reqwest::Method::PUT,
                    collection_url(&base(), id, &["inference"]),
                    request_file(&args[3]),
                ),
                operation @ ("enroll" | "rollback") => {
                    let revision: u64 = args[3].parse()
                        .unwrap_or_else(|_| die("expected revision must be an unsigned integer"));
                    (
                        reqwest::Method::POST,
                        collection_url(&base(), id, &["inference", operation]),
                        serde_json::json!({"expected_revision": revision}),
                    )
                }
                _ => die("usage: mmctl inference bind <collection> <binding.json> | enroll|rollback <collection> <expected-revision>"),
            };
            let url = url.unwrap_or_else(|error| die(error));
            let response = auth(client().request(method, url))
                .json(&payload)
                .send()
                .unwrap_or_else(|error| die(&error.to_string()));
            println!("{}", pretty(&check(response)));
        }
        Some("inference") if args.len() == 3 => {
            let (method, url) = inference_request(&base(), &args[1], &args[2])
                .unwrap_or_else(|error| die(&error));
            let response = auth(client().request(method, url))
                .send()
                .unwrap_or_else(|error| die(&error.to_string()));
            println!("{}", pretty(&check(response)));
        }
        Some("apply") => {
            let path = args
                .iter()
                .position(|a| a == "-f")
                .and_then(|i| args.get(i + 1))
                .unwrap_or_else(|| die("usage: mmctl apply -f <file.yaml>"));
            let yaml =
                std::fs::read_to_string(path).unwrap_or_else(|e| die(&format!("read {path}: {e}")));
            let route = match yaml_kind(&yaml).as_str() {
                "ChronologyRules" => "/v1/chronology-rules",
                "Shape" => "/v1/shapes",
                "ProviderConfig" => "/v1/providers",
                "Runbook" => "/v1/runbooks",
                _ => die(
                    "file must declare kind: Shape | ProviderConfig | Runbook | ChronologyRules",
                ),
            };
            let body = check(
                auth(client().post(format!("{}{route}", base())))
                    .header("content-type", "text/yaml")
                    .body(yaml)
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
            );
            println!("{}", pretty(&body));
        }
        Some("run") => {
            let name = args
                .get(1)
                .unwrap_or_else(|| die("usage: mmctl run <runbook> [--version-id V] [--watch]"));
            let version = args
                .iter()
                .position(|a| a == "--version-id")
                .and_then(|i| args.get(i + 1))
                .map(|v| format!("?version_id={v}"))
                .unwrap_or_default();
            let body = check(
                auth(client().post(format!("{}/v1/runbooks/{name}/runs{version}", base())))
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
            );
            println!("{}", pretty(&body));
            if args.iter().any(|a| a == "--watch") {
                let run_id = body["run_id"].as_str().unwrap_or_default().to_string();
                loop {
                    std::thread::sleep(Duration::from_secs(2));
                    let run = check(
                        auth(client().get(format!("{}/v1/runs/{run_id}", base())))
                            .send()
                            .unwrap_or_else(|e| die(&e.to_string())),
                    );
                    let state = run["state"].as_str().unwrap_or_default().to_string();
                    println!("{}", pretty(&run));
                    if state != "running" {
                        if state == "awaiting_approval" {
                            println!("approve with: mmctl approve {run_id} <step-ordinal>");
                        }
                        break;
                    }
                }
            }
        }
        Some("approve") => {
            let run_id = args
                .get(1)
                .unwrap_or_else(|| die("usage: mmctl approve <run-id> <step-ordinal>"));
            let ordinal = args
                .get(2)
                .unwrap_or_else(|| die("usage: mmctl approve <run-id> <step-ordinal>"));
            let body = check(
                auth(client().post(format!(
                    "{}/v1/runs/{run_id}/steps/{ordinal}/approve",
                    base()
                )))
                .send()
                .unwrap_or_else(|e| die(&e.to_string())),
            );
            println!("{}", pretty(&body));
        }
        Some("runbook") => match args.get(1).map(String::as_str) {
            Some("list") => {
                let body = check(
                    auth(client().get(format!("{}/v1/runbooks", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("info") => {
                let name = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl runbook info <name[@version]>"));
                let body = check(
                    auth(client().get(format!("{}/v1/runbooks/{name}", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("validate") => {
                let path = args
                    .iter()
                    .position(|a| a == "-f")
                    .and_then(|i| args.get(i + 1))
                    .unwrap_or_else(|| {
                        die("usage: mmctl runbook validate -f <file.yaml> [--suggest]")
                    });
                let yaml = std::fs::read_to_string(path)
                    .unwrap_or_else(|e| die(&format!("read {path}: {e}")));
                let suggest = args.iter().any(|a| a == "--suggest");
                let body = check(
                    auth(
                        client().post(format!("{}/v1/runbooks/validate?suggest={suggest}", base())),
                    )
                    .header("content-type", "text/yaml")
                    .body(yaml)
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            _ => die("usage: mmctl runbook list|info <name>|validate -f <file.yaml>"),
        },
        Some("token") if args.len() == 4 && args[1] == "issue" && args[2] == "--request" => {
            let body = check(
                auth(client().post(format!("{}/v1/access-tokens", base())))
                    .json(&request_file(&args[3]))
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
            );
            println!("{}", pretty(&body));
        }
        Some("token") if args.get(1).map(String::as_str) == Some("issue") => {
            let uid = args.get(2).unwrap_or_else(|| {
                die("usage: mmctl token issue <uid> <level> <scopes,csv> [compartments,csv]")
            });
            let level: i32 = args
                .get(3)
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| die("level must be an integer"));
            let scopes: Vec<&str> = args
                .get(4)
                .map(|s| s.split(',').collect())
                .unwrap_or_else(|| die("scopes required (comma-separated)"));
            let compartments: Vec<&str> = args
                .get(5)
                .map(|s| s.split(',').filter(|x| !x.is_empty()).collect())
                .unwrap_or_default();
            let body = check(
                auth(client().post(format!("{}/v1/access-tokens", base())))
                    .json(&serde_json::json!({
                        "uid": uid, "access_level": level,
                        "scopes": scopes, "compartments": compartments,
                    }))
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
            );
            println!("{}", pretty(&body));
        }
        Some("author") => match args.get(1).map(String::as_str) {
            Some("patterns") => {
                let body = check(
                    auth(client().get(format!("{}/v1/authoring/patterns", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("pattern") => {
                let id = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl author pattern <id>"));
                let body = check(
                    auth(client().get(format!("{}/v1/authoring/patterns/{id}", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("new") => {
                let name = args.get(2).unwrap_or_else(|| {
                    die("usage: mmctl author new <name> [--pattern <id>] [--seed]")
                });
                let mut req = serde_json::json!({ "name": name });
                if let Some(p) = flag_value(&args, "--pattern") {
                    req["pattern_id"] = serde_json::json!(p);
                }
                if args.iter().any(|a| a == "--seed") {
                    req["seed_from_exemplar"] = serde_json::json!(true);
                }
                let body = check(
                    auth(client().post(format!("{}/v1/authoring/drafts", base())))
                        .json(&req)
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("list") => {
                let body = check(
                    auth(client().get(format!("{}/v1/authoring/drafts", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("show") => {
                let id = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl author show <draft-id>"));
                let body = check(
                    auth(client().get(format!("{}/v1/authoring/drafts/{id}", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("answer") => {
                let id = args.get(2).unwrap_or_else(|| {
                    die("usage: mmctl author answer <draft-id> -f <answers.yaml>")
                });
                let path = flag_value(&args, "-f").unwrap_or_else(|| {
                    die("usage: mmctl author answer <draft-id> -f <answers.yaml>")
                });
                let yaml = std::fs::read_to_string(path)
                    .unwrap_or_else(|e| die(&format!("read {path}: {e}")));
                let answers: serde_json::Value = serde_saphyr::from_str_with_options(&yaml, serde_saphyr::options! { merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary, with_snippet: false })
                    .unwrap_or_else(|e| die(&format!("answers yaml: {e}")));
                // --no-materialize stores the answers WITHOUT regenerating
                // documents — the flag for seeded or assist-edited drafts,
                // where re-materialization would replace those documents.
                let materialize = !args.iter().any(|a| a == "--no-materialize");
                let body = check(
                    auth(client().put(format!("{}/v1/authoring/drafts/{id}/answers", base())))
                        .json(&serde_json::json!({ "answers": answers, "materialize": materialize }))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("validate") => {
                let id = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl author validate <draft-id>"));
                let body = check(
                    auth(client().post(format!(
                        "{}/v1/authoring/drafts/{id}/validate",
                        base()
                    )))
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("assist") => {
                let id = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl author assist <draft-id> [--description D] [--instructions I] [--provider P] [--model M] [--tier T]"));
                let mut req = serde_json::json!({});
                for (flag, key) in [
                    ("--description", "description"),
                    ("--instructions", "instructions"),
                    ("--provider", "provider"),
                    ("--model", "model"),
                    ("--tier", "tier"),
                ] {
                    if let Some(v) = flag_value(&args, flag) {
                        req[key] = serde_json::json!(v);
                    }
                }
                let body = check(
                    auth(client().post(format!("{}/v1/authoring/drafts/{id}/assist", base())))
                        .json(&req)
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("export") => {
                let id = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl author export <draft-id> --out <dir>"));
                let out = flag_value(&args, "--out")
                    .unwrap_or_else(|| die("usage: mmctl author export <draft-id> --out <dir>"));
                let body = check(
                    auth(client().post(format!("{}/v1/authoring/drafts/{id}/export", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                let out_dir = std::path::Path::new(out);
                let files = body["files"].as_object().cloned().unwrap_or_default();
                let mut written: std::collections::BTreeMap<String, String> = Default::default();
                for (path, yaml) in &files {
                    if !safe_rel_path(path) {
                        die(&format!("bundle names an unsafe path '{path}' — refusing"));
                    }
                    let yaml = yaml.as_str().unwrap_or_default();
                    let target = out_dir.join(path);
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent)
                            .unwrap_or_else(|e| die(&format!("mkdir {}: {e}", parent.display())));
                    }
                    std::fs::write(&target, yaml)
                        .unwrap_or_else(|e| die(&format!("write {}: {e}", target.display())));
                    // Verify what actually landed on disk, not what we held
                    // in memory.
                    written.insert(path.clone(), read_normalized(&target));
                }
                verify_bundle_files(&body, &written).unwrap_or_else(|e| die(&e));
                let bundle_path = out_dir.join("bundle.json");
                std::fs::write(
                    &bundle_path,
                    pretty(&body),
                )
                .unwrap_or_else(|e| die(&format!("write {}: {e}", bundle_path.display())));
                eprintln!(
                    "exported + verified {} files to {} (manifest {})",
                    written.len(),
                    out_dir.display(),
                    body["manifest_hash"].as_str().unwrap_or_default()
                );
                println!("{}", pretty(&body["validation"]));
            }
            _ => die("usage: mmctl author patterns | pattern <id> | new <name> [--pattern <id>] [--seed] | list | show <draft-id> | answer <draft-id> -f <answers.yaml> [--no-materialize] | validate <draft-id> | assist <draft-id> [...] | export <draft-id> --out <dir>"),
        },
        Some("bundle") if args.get(1).map(String::as_str) == Some("apply") => {
            // The prod-deploy path: verify hashes, then POST each file in
            // apply_order through the SAME kind-sniffed routes `apply` uses.
            let path = flag_value(&args, "-f")
                .unwrap_or_else(|| die("usage: mmctl bundle apply -f <bundle.json> [--dir <dir>]"));
            let raw = std::fs::read_to_string(path)
                .unwrap_or_else(|e| die(&format!("read {path}: {e}")));
            let bundle: serde_json::Value =
                serde_json::from_str(&raw).unwrap_or_else(|e| die(&format!("bundle json: {e}")));
            if bundle["kind"].as_str() != Some("MunariumAuthoringBundle") {
                die("file is not an munarium authoring bundle (kind: MunariumAuthoringBundle)");
            }
            // --dir: the git-reviewed files on disk are the source; each must
            // still match the bundle's declared hash (LF-normalized, so an
            // autocrlf checkout is not a false integrity alarm).
            let files: std::collections::BTreeMap<String, String> =
                if let Some(dir) = flag_value(&args, "--dir") {
                    bundle["hashes"]
                        .as_object()
                        .map(|m| m.keys())
                        .into_iter()
                        .flatten()
                        .map(|p| {
                            if !safe_rel_path(p) {
                                die(&format!("bundle names an unsafe path '{p}' — refusing"));
                            }
                            let f = std::path::Path::new(dir).join(p);
                            (p.clone(), read_normalized(&f))
                        })
                        .collect()
                } else {
                    bundle["files"]
                        .as_object()
                        .map(|m| {
                            m.iter()
                                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                                .collect()
                        })
                        .unwrap_or_default()
                };
            verify_bundle_files(&bundle, &files).unwrap_or_else(|e| die(&e));
            let order: Vec<String> = bundle["apply_order"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            for p in &order {
                let yaml = files
                    .get(p)
                    .unwrap_or_else(|| die(&format!("apply_order names unknown file '{p}'")));
                let route = match yaml_kind(yaml).as_str() {
                    "Shape" => "/v1/shapes",
                    "Runbook" => "/v1/runbooks",
                    other => die(&format!(
                        "'{p}' declares kind '{other}' — a bundle holds only Shape and Runbook"
                    )),
                };
                let body = check(
                    auth(client().post(format!("{}{route}", base())))
                        .header("content-type", "text/yaml")
                        .body(yaml.clone())
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                eprintln!("applied {p}");
                println!("{}", pretty(&body));
            }
        }
        Some("bulk") => match args.get(1).map(String::as_str) {
            // Chunked, resumable corpus upload over the bulk-session plane.
            // Idempotent end to end: re-running the same directory re-sends
            // only what the server still reports as needed.
            Some("upload") => {
                let dir = flag_value(&args, "--dir").unwrap_or_else(|| {
                    die("usage: mmctl bulk upload --dir <dir> [--prefix <p/>] [--label L] [--resume <bulk-id>] [--chunk-files N] [--chunk-bytes N]")
                });
                let prefix = flag_value(&args, "--prefix").cloned().unwrap_or_default();
                if !prefix.is_empty() && !prefix.ends_with('/') {
                    die("--prefix must end with '/'");
                }
                let chunk_files: usize = flag_value(&args, "--chunk-files")
                    .map(|v| v.parse().unwrap_or_else(|_| die("--chunk-files must be an integer")))
                    .unwrap_or(400)
                    .min(500);
                let chunk_bytes: u64 = flag_value(&args, "--chunk-bytes")
                    .map(|v| v.parse().unwrap_or_else(|_| die("--chunk-bytes must be an integer")))
                    .unwrap_or(140_000_000);

                // Walk the directory: logical path = prefix + rel path ('/').
                let root = std::path::Path::new(dir);
                if !root.is_dir() {
                    die(&format!("--dir {dir} is not a directory"));
                }
                let mut paths: Vec<(String, std::path::PathBuf)> = Vec::new();
                let mut stack = vec![root.to_path_buf()];
                while let Some(d) = stack.pop() {
                    let entries = std::fs::read_dir(&d)
                        .unwrap_or_else(|e| die(&format!("read_dir {}: {e}", d.display())));
                    for entry in entries {
                        let entry = entry.unwrap_or_else(|e| die(&e.to_string()));
                        let p = entry.path();
                        if p.is_dir() {
                            stack.push(p);
                        } else if p.is_file() {
                            let rel = p
                                .strip_prefix(root)
                                .unwrap_or_else(|e| die(&e.to_string()))
                                .to_string_lossy()
                                .replace('\\', "/");
                            paths.push((format!("{prefix}{rel}"), p));
                        }
                    }
                }
                paths.sort();
                if paths.is_empty() {
                    die("no files found");
                }
                eprintln!("hashing {} files...", paths.len());
                let mut manifest = Vec::with_capacity(paths.len());
                let mut by_name: std::collections::HashMap<String, (std::path::PathBuf, String, u64)> =
                    Default::default();
                for (logical, p) in &paths {
                    let bytes = std::fs::read(p)
                        .unwrap_or_else(|e| die(&format!("read {}: {e}", p.display())));
                    let sha = sha256_hex(&bytes);
                    let media = media_type_for(logical);
                    manifest.push(serde_json::json!({
                        "filename": logical, "sha256": sha,
                        "bytes_len": bytes.len(), "media_type": media,
                    }));
                    by_name.insert(logical.clone(), (p.clone(), media.to_string(), bytes.len() as u64));
                }

                // Open (or resume) the session; the server's diff is the
                // work list — no client-side ledger required.
                let (bulk_id, needed): (String, Vec<String>) =
                    if let Some(resume) = flag_value(&args, "--resume") {
                        let body = check(
                            auth(client().get(format!(
                                "{}/v1/ingest/bulk/{resume}?include_needed=true",
                                base()
                            )))
                            .send()
                            .unwrap_or_else(|e| die(&e.to_string())),
                        );
                        if body["status"].as_str() != Some("open") {
                            die(&format!(
                                "session {resume} is {}; only open sessions accept chunks",
                                body["status"].as_str().unwrap_or("unknown")
                            ));
                        }
                        let needed = body["needed"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        (resume.clone(), needed)
                    } else {
                        let mut req = serde_json::json!({ "files": manifest });
                        if let Some(label) = flag_value(&args, "--label") {
                            req["label"] = serde_json::json!(label);
                        }
                        let body = check(
                            auth(client().post(format!("{}/v1/ingest/bulk", base())))
                                .json(&req)
                                .send()
                                .unwrap_or_else(|e| die(&e.to_string())),
                        );
                        let bulk_id = body["bulk_id"].as_str().unwrap_or_default().to_string();
                        eprintln!(
                            "session {bulk_id}: {} total, {} already present, {} needed",
                            body["total"], body["already_present"],
                            body["needed"].as_array().map(|a| a.len()).unwrap_or(0)
                        );
                        let needed = body["needed"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        (bulk_id, needed)
                    };

                // Chunk by count AND raw bytes; retry each chunk (idempotent).
                use base64::Engine as _;
                let mut sent = 0usize;
                let mut chunk: Vec<serde_json::Value> = Vec::new();
                let mut chunk_size = 0u64;
                let total_needed = needed.len();
                let flush = |chunk: &mut Vec<serde_json::Value>, sent: &mut usize| {
                    if chunk.is_empty() {
                        return;
                    }
                    let files: Vec<serde_json::Value> = std::mem::take(chunk);
                    let n = files.len();
                    let mut attempt = 0;
                    loop {
                        attempt += 1;
                        let resp = auth(client().post(format!(
                            "{}/v1/ingest/bulk/{bulk_id}/chunk",
                            base()
                        )))
                        .json(&serde_json::json!({ "files": files }))
                        .send();
                        match resp {
                            Ok(r) if r.status().is_success() => {
                                let body: serde_json::Value = r.json().unwrap_or_default();
                                *sent += n;
                                eprintln!(
                                    "chunk ok ({n} files; {sent}/{total_needed}): stored {} skipped {} pending {} failed {}",
                                    body["stored"], body["skipped_existing"],
                                    body["pending"], body["failed"]
                                );
                                let errs: Vec<&serde_json::Value> = body["results"]
                                    .as_array()
                                    .map(|a| a.iter().filter(|x| !x["error"].is_null()).collect())
                                    .unwrap_or_default();
                                for e in errs.iter().take(5) {
                                    eprintln!("  FAILED {}: {}", e["filename"], e["error"]);
                                }
                                if errs.len() > 5 {
                                    eprintln!("  ... {} more per-file failures", errs.len() - 5);
                                }
                                break;
                            }
                            Ok(r) if attempt < 4 && r.status().is_server_error() => {
                                eprintln!("chunk attempt {attempt} got {}; retrying...", r.status());
                                std::thread::sleep(Duration::from_secs(5 * attempt));
                            }
                            Ok(r) => {
                                let body: serde_json::Value = r.json().unwrap_or_default();
                                die(&format!("chunk failed: {body}"));
                            }
                            Err(e) if attempt < 4 => {
                                eprintln!("chunk attempt {attempt} error {e}; retrying...");
                                std::thread::sleep(Duration::from_secs(5 * attempt));
                            }
                            Err(e) => die(&format!("chunk failed: {e}")),
                        }
                    }
                };
                for name in &needed {
                    let Some((path, media, len)) = by_name.get(name) else {
                        eprintln!("WARNING: server needs '{name}' but it is not under --dir; skipping");
                        continue;
                    };
                    if chunk.len() >= chunk_files || (chunk_size + len > chunk_bytes && !chunk.is_empty())
                    {
                        flush(&mut chunk, &mut sent);
                        chunk_size = 0;
                    }
                    let bytes = std::fs::read(path)
                        .unwrap_or_else(|e| die(&format!("read {}: {e}", path.display())));
                    chunk.push(serde_json::json!({
                        "filename": name, "media_type": media,
                        "content_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                    }));
                    chunk_size += len;
                }
                flush(&mut chunk, &mut sent);

                // Finalize: the server re-verifies every manifest entry.
                let body = check(
                    auth(client().post(format!(
                        "{}/v1/ingest/bulk/{bulk_id}/complete",
                        base()
                    )))
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
                if body["status"].as_str() != Some("completed") {
                    die(&format!(
                        "session {bulk_id} incomplete — resume with: mmctl bulk upload --dir {dir} --prefix '{prefix}' --resume {bulk_id}"
                    ));
                }
            }
            Some("status") => {
                let id = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl bulk status <bulk-id> [--needed]"));
                let needed = args.iter().any(|a| a == "--needed");
                let body = check(
                    auth(client().get(format!(
                        "{}/v1/ingest/bulk/{id}?include_needed={needed}",
                        base()
                    )))
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("complete") => {
                let id = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl bulk complete <bulk-id>"));
                let body = check(
                    auth(client().post(format!("{}/v1/ingest/bulk/{id}/complete", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            _ => die("usage: mmctl bulk upload --dir <dir> [--prefix <p/>] [--label L] [--resume <bulk-id>] | bulk status <bulk-id> [--needed] | bulk complete <bulk-id>"),
        },
        Some("get") if args.get(1).map(String::as_str) == Some("run") => {
            let run_id = args
                .get(2)
                .unwrap_or_else(|| die("usage: mmctl get run <run-id>"));
            let body = check(
                auth(client().get(format!("{}/v1/runs/{run_id}", base())))
                    .send()
                    .unwrap_or_else(|e| die(&e.to_string())),
            );
            println!("{}", pretty(&body));
        }
        // The derived-index tier. Reporting and operating
        // on artifacts; nothing here changes which index version is ACTIVE,
        // and a mirror build never writes the `serving` binding.
        Some("datastore") => match args.get(1).map(String::as_str) {
            Some("activate") if args.len() == 5 => {
                let url = collection_url(&base(), &args[2], &["activate-index"])
                    .unwrap_or_else(|error| die(error));
                let expected = (args[4] != "--no-active").then_some(&args[4]);
                let body = check(
                    auth(client().post(url))
                        .json(&serde_json::json!({
                            "index_version_id": args[3],
                            "expected_active": expected,
                        }))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
                if body["activated"].as_bool() == Some(false) {
                    std::process::exit(3);
                }
            }
            Some("activate") => die("usage: mmctl datastore activate <collection> <index-version> <expected-active|--no-active>"),
            Some("status") => {
                let v = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl datastore status <index-version-id>"));
                let body = check(
                    auth(client().get(format!("{}/v1/index-artifacts/{v}", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("verify") => {
                let v = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl datastore verify <index-version-id>"));
                let body = check(
                    auth(client().post(format!("{}/v1/index-artifacts/{v}/verify", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
                // Exit 3 on an artifact that failed verification, so CI can
                // tell a broken artifact from a broken command -- the same
                // convention `mmctl matrix verify` uses.
                let failed = body["results"]
                    .as_array()
                    .map(|r| r.iter().any(|x| x["verified"] == serde_json::Value::Bool(false)))
                    .unwrap_or(false);
                if failed {
                    std::process::exit(3);
                }
            }
            Some("rebuild") => {
                let v = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl datastore rebuild <index-version-id>"));
                let body = check(
                    auth(client().post(format!("{}/v1/index-artifacts/{v}/rebuild", base())))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("backfill") => {
                let c = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl datastore backfill <collection-id>"));
                let body = check(
                    auth(client().post(format!("{}/v1/index-artifacts/backfill", base())))
                        .json(&serde_json::json!({ "collection_id": c }))
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
                // Incomplete is not an error -- a version another node is
                // building will finish -- but it is not success either, and a
                // rollout gate must be able to tell the difference.
                if body["complete"] != serde_json::Value::Bool(true) {
                    std::process::exit(3);
                }
            }
            Some("bind") => {
                // mmctl datastore bind <index-version-id> <staged|shadow> <artifact-id>
                //     [--expect <generation>] [--reason <text>]
                let v = args
                    .get(2)
                    .unwrap_or_else(|| die("usage: mmctl datastore bind <index-version-id> <staged|shadow> <artifact-id> [--expect <generation>] [--reason <text>]"));
                let slot = args
                    .get(3)
                    .unwrap_or_else(|| die("bind needs a slot: staged or shadow"));
                let artifact = args
                    .get(4)
                    .unwrap_or_else(|| die("bind needs an artifact id"));
                let mut body = serde_json::json!({ "slot": slot, "artifact_id": artifact });
                let mut i = 5;
                while i < args.len() {
                    match args[i].as_str() {
                        "--expect" => {
                            let g: i64 = args
                                .get(i + 1)
                                .and_then(|x| x.parse().ok())
                                .unwrap_or_else(|| die("--expect needs a generation number"));
                            body["expected_generation"] = serde_json::json!(g);
                            i += 2;
                        }
                        "--reason" => {
                            let r = args.get(i + 1).unwrap_or_else(|| die("--reason needs text"));
                            body["reason"] = serde_json::json!(r);
                            i += 2;
                        }
                        other => die(&format!("unknown flag {other:?}")),
                    }
                }
                let body = check(
                    auth(client().post(format!("{}/v1/index-artifacts/{v}/bind", base())))
                        .json(&body)
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("promote") => {
                // mmctl datastore promote <index-version-id> --staged <g> [--serving <g>] [--reason <text>]
                let v = args.get(2).unwrap_or_else(|| {
                    die("usage: mmctl datastore promote <index-version-id> --staged <generation> [--serving <generation>] [--reason <text>]")
                });
                let mut staged: Option<i64> = None;
                let mut serving: i64 = 0;
                let mut reason: Option<String> = None;
                let mut i = 3;
                while i < args.len() {
                    match args[i].as_str() {
                        "--staged" => {
                            staged = args.get(i + 1).and_then(|x| x.parse().ok());
                            i += 2;
                        }
                        "--serving" => {
                            serving = args
                                .get(i + 1)
                                .and_then(|x| x.parse().ok())
                                .unwrap_or_else(|| die("--serving needs a generation"));
                            i += 2;
                        }
                        "--reason" => {
                            reason = args.get(i + 1).cloned();
                            i += 2;
                        }
                        other => die(&format!("unknown flag {other:?}")),
                    }
                }
                let staged =
                    staged.unwrap_or_else(|| die("promote needs --staged <generation>, read from datastore status"));
                let mut body = serde_json::json!({
                    "expected_staged_generation": staged,
                    "expected_serving_generation": serving,
                });
                if let Some(r) = reason {
                    body["reason"] = serde_json::json!(r);
                }
                let body = check(
                    auth(client().post(format!("{}/v1/index-artifacts/{v}/promote", base())))
                        .json(&body)
                        .send()
                        .unwrap_or_else(|e| die(&e.to_string())),
                );
                println!("{}", pretty(&body));
            }
            Some("rollout") => {
                // mmctl datastore rollout get <kind> <id>
                // mmctl datastore rollout set <kind> <id> <postgres|datastore>
                //     [--prewarm] [--expect <g>] [--reason <text>]
                match args.get(2).map(String::as_str) {
                    Some("get") => {
                        let kind = args.get(3).unwrap_or_else(|| die("rollout get <kind> <id>"));
                        let id = args.get(4).unwrap_or_else(|| die("rollout get <kind> <id>"));
                        let body = check(
                            auth(client().get(format!(
                                "{}/v1/retrieval-rollout/{kind}/{id}",
                                base()
                            )))
                            .send()
                            .unwrap_or_else(|e| die(&e.to_string())),
                        );
                        println!("{}", pretty(&body));
                    }
                    Some("set") => {
                        let kind = args
                            .get(3)
                            .unwrap_or_else(|| die("rollout set <kind> <id> <serving>"));
                        let id = args
                            .get(4)
                            .unwrap_or_else(|| die("rollout set <kind> <id> <serving>"));
                        let serving = args
                            .get(5)
                            .unwrap_or_else(|| die("rollout set <kind> <id> <postgres|datastore>"));
                        let mut body = serde_json::json!({
                            "scope_kind": kind, "scope_id": id, "serving": serving,
                            "prewarm_staged": false,
                        });
                        let mut i = 6;
                        while i < args.len() {
                            match args[i].as_str() {
                                "--prewarm" => {
                                    body["prewarm_staged"] = serde_json::json!(true);
                                    i += 1;
                                }
                                "--expect" => {
                                    let g: i64 = args
                                        .get(i + 1)
                                        .and_then(|x| x.parse().ok())
                                        .unwrap_or_else(|| die("--expect needs a generation"));
                                    body["expected_generation"] = serde_json::json!(g);
                                    i += 2;
                                }
                                "--reason" => {
                                    let r =
                                        args.get(i + 1).unwrap_or_else(|| die("--reason needs text"));
                                    body["reason"] = serde_json::json!(r);
                                    i += 2;
                                }
                                other => die(&format!("unknown flag {other:?}")),
                            }
                        }
                        let body = check(
                            auth(client().put(format!("{}/v1/retrieval-rollout", base())))
                                .json(&body)
                                .send()
                                .unwrap_or_else(|e| die(&e.to_string())),
                        );
                        println!("{}", pretty(&body));
                    }
                    _ => die("usage: mmctl datastore rollout get <kind> <id> | set <kind> <id> <postgres|datastore> [--prewarm] [--expect <g>] [--reason <text>]"),
                }
            }
            Some("jobs") => {
                // mmctl datastore jobs enqueue <backfill|rebuild|direct> <target> [--max-chars N] [--watermark N]
                // mmctl datastore jobs get <job-id> | list | cancel <job-id>
                match args.get(2).map(String::as_str) {
                    Some("enqueue") => {
                        let kind = args
                            .get(3)
                            .unwrap_or_else(|| die("jobs enqueue <backfill|rebuild|direct> <target>"));
                        let target = args
                            .get(4)
                            .unwrap_or_else(|| die("jobs enqueue needs a target id"));
                        let mut body = if kind == "rebuild" {
                            serde_json::json!({ "kind": kind, "index_version_id": target })
                        } else {
                            serde_json::json!({ "kind": kind, "collection_id": target })
                        };
                        let mut i = 5;
                        while i < args.len() {
                            match args[i].as_str() {
                                "--max-chars" => {
                                    body["max_chars"] = serde_json::json!(args
                                        .get(i + 1)
                                        .and_then(|x| x.parse::<u64>().ok())
                                        .unwrap_or_else(|| die("--max-chars needs a number")));
                                    i += 2;
                                }
                                "--watermark" => {
                                    body["watermark_seq"] = serde_json::json!(args
                                        .get(i + 1)
                                        .and_then(|x| x.parse::<u64>().ok())
                                        .unwrap_or_else(|| die("--watermark needs a number")));
                                    i += 2;
                                }
                                other => die(&format!("unknown flag {other:?}")),
                            }
                        }
                        let body = check(
                            auth(client().post(format!("{}/v1/index-build-jobs", base())))
                                .json(&body)
                                .send()
                                .unwrap_or_else(|e| die(&e.to_string())),
                        );
                        println!("{}", pretty(&body));
                    }
                    Some("get") => {
                        let id = args.get(3).unwrap_or_else(|| die("jobs get <job-id>"));
                        let body = check(
                            auth(client().get(format!("{}/v1/index-build-jobs/{id}", base())))
                                .send()
                                .unwrap_or_else(|e| die(&e.to_string())),
                        );
                        println!("{}", pretty(&body));
                        // A poller in a script needs the state as an exit code:
                        // 0 done, 3 not yet, 4 failed.
                        match body["state"].as_str() {
                            Some("succeeded") => {}
                            Some("failed") | Some("cancelled") => std::process::exit(4),
                            _ => std::process::exit(3),
                        }
                    }
                    Some("list") => {
                        let body = check(
                            auth(client().get(format!("{}/v1/index-build-jobs", base())))
                                .send()
                                .unwrap_or_else(|e| die(&e.to_string())),
                        );
                        println!("{}", pretty(&body));
                    }
                    Some("cancel") => {
                        let id = args.get(3).unwrap_or_else(|| die("jobs cancel <job-id>"));
                        let body = check(
                            auth(client()
                                .post(format!("{}/v1/index-build-jobs/{id}/cancel", base())))
                            .send()
                            .unwrap_or_else(|e| die(&e.to_string())),
                        );
                        println!("{}", pretty(&body));
                    }
                    _ => die("usage: mmctl datastore jobs enqueue <kind> <target> | get <job-id> | list | cancel <job-id>"),
                }
            }
            _ => die(
                "usage: mmctl datastore status <index-version-id> | verify <index-version-id> |                  rebuild <index-version-id> | backfill <collection-id> |                  bind <index-version-id> <staged|shadow> <artifact-id> [--expect <g>] [--reason <text>] |                  promote <index-version-id> --staged <g> [--serving <g>] |                  rollout get|set ... | jobs enqueue|get|list|cancel ...",
            ),
        },
        Some("eval") => eval::dispatch(&args[1..]),
        // One CLI for GitOps across both trees: every
        // `mmctl matrix` call is a REST call to Matrix's own API, forwarded
        // verbatim. No matrix/ crate is linked — ground rule 1.
        Some("matrix") => matrix::dispatch(&args),
        _ => {
            eprintln!("mmctl {} — usage:", env!("CARGO_PKG_VERSION"));
            eprintln!(
                "  apply -f <file.yaml>                    (Shape | ProviderConfig | Runbook)"
            );
            eprintln!("  eval run | resume | report | grade | export | import");
            eprintln!("  run <runbook> [--version-id V] [--watch]");
            eprintln!("  approve <run-id> <step-ordinal>");
            eprintln!("  get run <run-id>");
            eprintln!("  inference status|probe <endpoint>    (mgmt token; probe spends budget)");
            eprintln!("  inference bind <collection> <binding.json> | enroll|rollback <collection> <expected-revision>");
            eprintln!("  runbook list | runbook info <name> | runbook validate -f <file.yaml> [--suggest]");
            eprintln!("  author patterns | pattern <id> | new <name> [--pattern <id>] [--seed]");
            eprintln!("  author list | show <d> | answer <d> -f <answers.yaml> [--no-materialize] | validate <d> | assist <d> | export <d> --out <dir>");
            eprintln!("  bundle apply -f <bundle.json> [--dir <dir>]      (prod deploy; verifies hashes first)");
            eprintln!("  bulk upload --dir <dir> [--prefix <p/>] [--label L] [--resume <bulk-id>]   (chunked corpus load)");
            eprintln!("  bulk status <bulk-id> [--needed] | bulk complete <bulk-id>");
            eprintln!("  token issue <uid> <level> <scopes,csv> [compartments,csv]   (mgmt token)");
            eprintln!("  token issue --request <claims.json>   (mgmt token)");
            eprintln!("  datastore status <index-version-id> | verify <v> | rebuild <v> | backfill <collection-id> | bind <v> <staged|shadow> <artifact-id>");
            eprintln!("  datastore activate <collection> <index-version-id> <expected-active|--no-active>");
            eprintln!("        (derived-index artifacts; verify/backfill exit 3 on a failure or an incomplete scope)");
            eprintln!("{}", env_help());
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tls_tests {
    //! `mmctl` against a TLS stub with a certificate generated for the run:
    //! an untrusted certificate is refused before any request is sent, and
    //! the same certificate is accepted once its CA is in the bundle.

    #[test]
    fn inference_commands_use_the_correct_method_and_encode_the_endpoint() {
        for (command, method, route) in [
            ("status", reqwest::Method::GET, "inference-status"),
            ("probe", reqwest::Method::POST, "inference-probe"),
        ] {
            let (actual_method, url) =
                super::inference_request("https://localhost/", command, "test/a?#").unwrap();
            assert_eq!(actual_method, method);
            assert_eq!(url.path(), format!("/v1/providers/test%2Fa%3F%23/{route}"));
        }
    }

    #[test]
    fn collection_commands_encode_the_id_in_one_segment() {
        for (suffix, path) in [
            (&["activate-index"][..], "activate-index"),
            (&["inference"][..], "inference"),
            (&["inference", "enroll"][..], "inference/enroll"),
            (&["inference", "rollback"][..], "inference/rollback"),
        ] {
            let url =
                super::collection_url("https://localhost/", "collection/a?#", suffix).unwrap();
            assert_eq!(
                url.path(),
                format!("/v1/collections/collection%2Fa%3F%23/{path}")
            );
        }
    }

    #[test]
    fn the_usage_text_names_the_https_default_and_the_bundle() {
        let help = super::env_help();
        assert!(
            help.contains("MUNARIUMCTL_URL (default https://localhost:8080)"),
            "{help}"
        );
        assert!(!help.contains("http://"), "{help}");
        assert!(help.contains("MUNARIUMCTL_CA_BUNDLE_FILE"), "{help}");
    }
    use super::http_client;
    use std::io::{Read as _, Write as _};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct Stub {
        url: String,
        ca_pem: String,
        requests: Arc<AtomicUsize>,
    }

    /// A one-thread HTTPS stub for `host`, signed by a CA made for this run.
    fn stub(cert_names: &[&str], host: &str) -> Stub {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let ca_key = KeyPair::generate().unwrap();
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca, ca_key);
        let key = KeyPair::generate().unwrap();
        let names: Vec<String> = cert_names.iter().map(|n| n.to_string()).collect();
        let leaf = CertificateParams::new(names)
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .unwrap();
        let config = Arc::new(config);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let conn = rustls::ServerConnection::new(config.clone()).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let mut buf = [0u8; 4096];
                // A failed handshake (the client refused the certificate)
                // ends here, with no request read.
                let Ok(n) = tls.read(&mut buf) else { continue };
                if n == 0 {
                    continue;
                }
                seen.fetch_add(1, Ordering::SeqCst);
                let _ = tls.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                      content-length: 2\r\nconnection: close\r\n\r\n{}",
                );
                let _ = tls.flush();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        });
        Stub {
            url: format!("https://{host}:{port}/version"),
            ca_pem: ca_cert.pem(),
            requests,
        }
    }

    fn bundle(dir: &tempfile::TempDir, pem: &str) -> String {
        let path = dir.path().join("ca.crt");
        std::fs::write(&path, pem).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn an_untrusted_server_certificate_is_refused_and_accepted_with_the_bundle() {
        let stub = stub(&["localhost"], "localhost");
        let refused = http_client(None).unwrap().get(&stub.url).send();
        let err = refused.expect_err("a certificate from an unknown CA must be refused");
        assert!(err.is_connect() || err.is_request(), "{err:?}");
        assert_eq!(
            stub.requests.load(Ordering::SeqCst),
            0,
            "no request was sent"
        );

        let dir = tempfile::tempdir().unwrap();
        let path = bundle(&dir, &stub.ca_pem);
        let ok = http_client(Some(&path))
            .unwrap()
            .get(&stub.url)
            .send()
            .expect("trusted through the bundle");
        assert!(ok.status().is_success());
        assert_eq!(stub.requests.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_trusted_certificate_for_another_name_is_refused() {
        let stub = stub(&["matrix"], "localhost");
        let dir = tempfile::tempdir().unwrap();
        let path = bundle(&dir, &stub.ca_pem);
        assert!(http_client(Some(&path))
            .unwrap()
            .get(&stub.url)
            .send()
            .is_err());
        assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_named_bundle_that_is_missing_or_empty_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.crt");
        let err = http_client(Some(missing.to_str().unwrap())).unwrap_err();
        assert!(err.starts_with("MUNARIUMCTL_CA_BUNDLE_FILE"), "{err}");
        let empty = bundle(&dir, "");
        let err = http_client(Some(&empty)).unwrap_err();
        assert!(err.contains("holds no certificate"), "{err}");
    }
}
