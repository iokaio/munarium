// SPDX-License-Identifier: Apache-2.0
//! `munarium-server replicas`: what an operator can say about a Server that
//! stopped without signing off. Like `console-fleet` it needs the database
//! credential; it neither migrates the database nor creates a tenant.
use super::*;
use munarium_store_pg::fleet::{self, Confirmation};

const USAGE: &str = "usage: munarium-server replicas status [--environment E]\n       \
munarium-server replicas confirm-stopped REPLICA_ID --actor A [--environment E]";

/// Returns the exit status and the JSON to print.
pub(super) async fn execute(
    pool: &sqlx::PgPool,
    default_environment: &str,
    args: &[String],
) -> std::result::Result<(i32, serde_json::Value), String> {
    let (replica, rest) = match args {
        [command, rest @ ..] if command == "status" => (None, rest),
        [command, id, rest @ ..] if command == "confirm-stopped" && !id.starts_with('-') => {
            (Some(id), rest)
        }
        _ => return Err(USAGE.into()),
    };
    let mut flags = flags(rest)?;
    let environment = flags
        .remove("environment")
        .unwrap_or_else(|| default_environment.to_owned());
    let actor = flags
        .remove("actor")
        .map(|a| a.trim().to_owned())
        .filter(|a| (1..=200).contains(&a.chars().count()) && !a.chars().any(char::is_control));
    if !flags.is_empty() || replica.is_some() != actor.is_some() {
        return Err(USAGE.into());
    }
    let (Some(replica), Some(actor)) = (replica, actor) else {
        let known = known_replicas(pool, &environment)
            .await
            .map_err(|e| e.to_string())?;
        return Ok((
            0,
            serde_json::json!({
                "environment": environment,
                "live": known.live,
                "unconfirmed": known.unconfirmed,
            }),
        ));
    };
    let result = fleet::confirm_stopped(pool, &environment, replica, &actor)
        .await
        .map_err(|e| e.to_string())?;
    let (code, result, reason) = match result {
        Confirmation::Recorded => (0, "confirmed", None),
        Confirmation::Live => (EXIT_REFUSED, "refused", Some("replica_live")),
        Confirmation::Unknown => (EXIT_REFUSED, "refused", Some("replica_unknown")),
    };
    Ok((
        code,
        serde_json::json!({
            "environment": environment,
            "replica_id": replica,
            "result": result,
            "reason": reason,
        }),
    ))
}

pub(crate) async fn run(config: &crate::config::Config, args: &[String]) -> i32 {
    let url = crate::settings::direct_database_url().or(config.database_url.clone());
    let (crate::config::StoreKind::Postgres, Some(url)) = (config.store, url) else {
        eprintln!("replicas requires MUNARIUM_STORE=postgres and a database URL");
        return 2;
    };
    let Ok(pool) = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
    else {
        eprintln!("replicas: database unavailable");
        return 1;
    };
    match execute(&pool, &FleetIdentity::from_env().environment(), args).await {
        Ok((code, value)) => {
            println!("{value:#}");
            code
        }
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}
