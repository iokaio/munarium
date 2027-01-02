// SPDX-License-Identifier: Apache-2.0
//! `munarium-server migrate`: brings the database to the schema of this
//! release before its Servers start. It needs only the PostgreSQL settings.
use munarium_store_pg::{migrate, prepare, session};
use std::time::Duration;

const USAGE: &str =
    "usage: migrate [--check | --prepare | --unprepared] [--lock-wait-ms MILLISECONDS]";

#[derive(Default)]
struct Request {
    check: bool,
    prepare: bool,
    unprepared: bool,
    lock_wait: Option<Duration>,
}

fn parse(args: &[String]) -> Option<Request> {
    let mut request = Request::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--check" => request.check = true,
            "--prepare" => request.prepare = true,
            "--unprepared" => request.unprepared = true,
            "--lock-wait-ms" => {
                // PostgreSQL keeps the limit in a 32-bit integer.
                let millis = args.next()?.parse::<i32>().ok()?;
                request.lock_wait = Some(Duration::from_millis(millis.try_into().ok()?));
            }
            _ => return None,
        }
    }
    let modes = [request.check, request.prepare, request.unprepared];
    (modes.into_iter().filter(|active| *active).count() <= 1).then_some(request)
}

pub(crate) async fn run(args: &[String]) -> i32 {
    let Some(request) = parse(args) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let url = crate::settings::direct_database_url()
        .unwrap_or_else(|| crate::settings::DATABASE_URL.text());
    if crate::settings::STORE.text() != "postgres"
        || url == crate::settings::UNSET
        || url.trim().is_empty()
    {
        eprintln!("migrate requires MUNARIUM_STORE=postgres and a database URL");
        return 2;
    }
    if !request.check {
        crate::logging::init();
        crate::settings::warn_unknown();
    }
    let pool = session::pool_options().max_connections(1);
    let Ok(pool) = pool.connect(&url).await else {
        eprintln!("migrate: database unavailable");
        return 1;
    };
    let result = match pool.acquire().await {
        Ok(mut conn) if request.check => migrate::status(&mut conn).await,
        Ok(mut conn) if request.prepare => prepare::run(&mut conn, request.lock_wait).await,
        Ok(mut conn) => migrate::run(&mut conn, request.lock_wait, request.unprepared).await,
        Err(_) => {
            eprintln!("migrate: database unavailable");
            return 1;
        }
    };
    match result {
        Ok(status) if request.check => {
            println!("{:#}", serde_json::json!(status));
            0
        }
        Ok(status) if request.prepare => {
            println!(
                "The database is prepared. {} migrations are pending.",
                status.pending.len()
            );
            0
        }
        Ok(status) => {
            println!("{} migrations applied.", status.pending.len());
            0
        }
        Err(e) => {
            eprintln!("migrate: {e}");
            1
        }
    }
}

/// The store for a command that changes settings or records. It never updates
/// a database of an earlier release, because that ends the way back.
pub(crate) async fn current_store(url: &str) -> Result<munarium_store_pg::PgStore, String> {
    let tenant = munarium_store_pg::DEFAULT_TENANT;
    munarium_store_pg::PgStore::connect_current(url, tenant)
        .await
        .map_err(|e| match e {
            munarium_core::KernelError::InvalidInput(message) => message,
            _ => "database unavailable".into(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let parse = |text: &str| {
            parse(
                &text
                    .split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>(),
            )
        };
        let request = parse("--lock-wait-ms 0 --check").unwrap();
        assert!(request.check && request.lock_wait == Some(Duration::ZERO));
        assert!(parse("--unprepared --lock-wait-ms 500").unwrap().unprepared);
        assert!(!parse("").unwrap().unprepared);
        for refused in [
            "--prepare --unprepared",
            "--unprepared --prepare",
            "--check --unprepared",
            "--unprepared --check",
            "--chek",
            "--check --prepare",
            "--lock-wait-ms",
            "--lock-wait-ms -1",
            "--lock-wait-ms 2s",
        ] {
            assert!(parse(refused).is_none(), "{refused}");
        }
    }
}
