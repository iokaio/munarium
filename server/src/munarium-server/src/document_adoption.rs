// SPDX-License-Identifier: Apache-2.0
//! Deployment-wide review. Only a database operator can obtain the aggregate
//! or write a decision. The tenant console reads the flags separately.

use crate::replica_fleet::{self, FleetIdentity};
use munarium_limits::Limit;
use munarium_store_pg::document_defaults::adoption::{self, Decision, Proposal, Review};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

pub(crate) use munarium_store_pg::document_defaults::adoption::CAPABILITY;

const USAGE: &str = "usage: munarium-server document-defaults preview|accept \
    --switch larger_cache|larger_workers --expected-replicas N \
    [--review SHA256 --actor LABEL (accept only)]";

struct Request {
    proposal: Proposal,
    acceptance: Option<(String, String)>,
}

fn parse(args: &[String]) -> Result<Request, String> {
    let (action, rest) = args.split_first().ok_or(USAGE)?;
    let mut flags = replica_fleet::flags(rest)?;
    let workers = match flags.remove("switch").as_deref() {
        Some("larger_cache") => false,
        Some("larger_workers") => true,
        _ => return Err(USAGE.into()),
    };
    let expected = flags
        .remove("expected-replicas")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0)
        .ok_or("--expected-replicas must be a positive integer")?;
    let acceptance = match action.as_str() {
        "preview" => None,
        "accept" => {
            let digest = flags
                .remove("review")
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or("--review requires the SHA-256 from preview")?;
            let actor = flags
                .remove("actor")
                .map(|a| a.trim().to_owned())
                .filter(|a| {
                    (1..=200).contains(&a.chars().count()) && !a.chars().any(char::is_control)
                })
                .ok_or("--actor requires a label of 1 to 200 printable characters")?;
            Some((digest, actor))
        }
        _ => return Err(USAGE.into()),
    };
    if !flags.is_empty() {
        return Err(USAGE.into());
    }
    Ok(Request {
        proposal: Proposal {
            workers,
            expected,
            environment: FleetIdentity::from_env().environment(),
            cache_growth: [Limit::CacheText, Limit::CacheCoordinates]
                .into_iter()
                .map(|limit| limit.cache_bound(true) - limit.cache_bound(false))
                .sum(),
            cache_read_bytes: crate::state::Extraction::full_cache_read_bytes(true) as i64,
        },
        acceptance,
    })
}

#[test]
fn document_defaults_accepts_only_one_reviewed_one_way_change() {
    let args = |line: &str| {
        line.split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let digest = "a".repeat(64);
    let accept = format!(
        "accept --switch larger_cache --expected-replicas 2 --review {digest} --actor lead"
    );
    assert!(parse(&args(&accept)).is_ok());
    for extra in [
        "--value false",
        "--switch larger_workers",
        "--environment elsewhere",
        "--actor second",
    ] {
        assert!(parse(&args(&format!("{accept} {extra}"))).is_err());
    }
    for missing in [
        "--actor lead",
        "--switch larger_cache",
        "--expected-replicas 2",
        &format!("--review {digest}"),
    ] {
        assert!(parse(&args(&accept.replace(missing, ""))).is_err());
    }
    assert!(parse(&args("preview --switch larger_cache --expected-replicas 0")).is_err());
}

pub(crate) async fn run(args: &[String]) -> i32 {
    if crate::settings::STORE.text() != "postgres" {
        eprintln!("document-defaults requires MUNARIUM_STORE=postgres");
        return 2;
    }
    let request = match parse(args) {
        Ok(request) => request,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    // PgStore::connect also migrates and creates a tenant. A preview must do neither.
    let url = crate::settings::direct_database_url()
        .unwrap_or_else(|| crate::settings::DATABASE_URL.text());
    if url == crate::settings::UNSET || url.trim().is_empty() {
        eprintln!("document-defaults requires MUNARIUM_DATABASE_URL");
        return 2;
    }
    let Ok(pool) = munarium_store_pg::session::pool_options()
        .max_connections(1)
        .connect(&url)
        .await
    else {
        eprintln!("document-defaults: database unavailable");
        return 1;
    };
    match execute(&pool, &request).await {
        Ok((code, value)) => {
            println!("{value:#}");
            code
        }
        Err(_) => {
            eprintln!("document-defaults: could not read or record the decision. Check migrations, permissions and database availability, then preview again.");
            1
        }
    }
}

async fn preview(pool: &PgPool, request: &Request) -> sqlx::Result<(Review, Value)> {
    let state = adoption::preview(pool, &request.proposal).await?;
    let effect = state.effect();
    let review = hex::encode(Sha256::digest(effect.to_string()));
    let report = json!({"result":"preview","review":review,"effect":effect});
    Ok((state, report))
}

fn refused(mut report: Value, reason: &str) -> (i32, Value) {
    report["result"] = json!("refused");
    report["reason"] = json!(reason);
    (replica_fleet::EXIT_REFUSED, report)
}

async fn execute(pool: &PgPool, request: &Request) -> sqlx::Result<(i32, Value)> {
    let (state, mut report) = preview(pool, request).await?;
    let Some((review, actor)) = &request.acceptance else {
        return Ok((0, report));
    };
    if report["review"] != *review {
        return Ok(refused(report, "stale preview"));
    }
    match adoption::record(pool, state, actor, review).await? {
        Decision::Refused => return Ok(refused(report, "preflight")),
        Decision::Busy => {
            return Ok(refused(
                preview(pool, request).await?.1,
                "build, claim or adoption in progress",
            ))
        }
        Decision::Changed => return Ok(refused(preview(pool, request).await?.1, "stale preview")),
        Decision::Accepted => {}
    }
    report["result"] = json!("accepted");
    report["next"] = json!("Restart replicas and builders to load the stored choice.");
    Ok((0, report))
}
