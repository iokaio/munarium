// SPDX-License-Identifier: Apache-2.0
use super::{cleanup, AuditBodies, Duration, PgPool, Storage, Uuid};
use crate::{config::Config, settings as env, state};
use munarium_core::{KernelError, Result};
use munarium_store_objects::audit_bodies::Settings;

fn invalid(reason: &str) -> KernelError {
    KernelError::InvalidInput(reason.to_owned())
}
fn unavailable() -> KernelError {
    KernelError::Storage("audit body policy unavailable".into())
}

fn target(config: &Config) -> Result<(Config, String)> {
    let target = env::INTERACTION_BODY_STORE.text();
    if target == env::UNSET || target.eq_ignore_ascii_case(env::INTERACTION_ARCHIVE.text().trim()) {
        return Err(invalid(
            "MUNARIUM_INTERACTION_BODY_STORE needs a dedicated destination",
        ));
    }
    let (cfg, id) = state::audit_target(config, env::INTERACTION_BODY_STORE.name, target)?;
    Ok((cfg, state::request_hash(id.as_bytes())))
}

fn options(cap: usize, budget: usize, window: Option<f64>) -> Result<Settings> {
    let group = super::super::BATCH_BYTES.max(cap.saturating_mul(2));
    let memory = budget / 4;
    let uploads = match env::INTERACTION_BODY_UPLOADS.text().as_str() {
        env::UNSET => memory / group / 3,
        text => text
            .parse()
            .map_err(|_| invalid(env::INTERACTION_BODY_UPLOADS.name))?,
    };
    let millis = |spec: env::Spec| {
        spec.text()
            .parse::<u64>()
            .map(Duration::from_millis)
            .map_err(|_| invalid(spec.name))
    };
    let timeout = millis(env::INTERACTION_BODY_TIMEOUT_MS)?;
    // Without a recovery window the reader still operates and no sweep runs.
    let recovery = window
        .map(Duration::from_secs_f64)
        .unwrap_or_else(|| Duration::from_secs(65535 * 86400));
    let mut settings=Settings::new(group,memory,uploads,timeout,timeout,recovery)
        .map_err(|_|invalid("Audit upload buffers must fit one quarter of audit memory and timeout must be shorter than the recovery window"))?;
    settings.collect = millis(env::INTERACTION_BODY_COLLECT_MS)?;
    Ok(settings)
}

pub(crate) async fn start(
    config: &Config,
    pool: Option<&PgPool>,
    workers: &crate::lifecycle::Workers,
    budget: &std::sync::Arc<crate::body_budget::Budget>,
) -> Result<Option<Storage>> {
    let configured = env::INTERACTION_BODY_STORE.text() != env::UNSET;
    let Some(pool) = pool else {
        if configured {
            return Err(invalid("audit bodies require PostgreSQL"));
        }
        return Ok(None);
    };
    let policy: Option<(Uuid, String)> = munarium_store_pg::interaction_bodies::policy(pool)
        .await
        .map_err(|_| unavailable())?;
    if !configured && policy.is_none() {
        return Ok(None);
    }
    let (cfg, destination) = target(config)?;
    let (installation, stored) =
        policy.ok_or_else(|| invalid("run audit-bodies provision first"))?;
    if stored != destination {
        return Err(invalid("audit body destination changed"));
    }
    let window = crate::recovery_window::seconds().map_err(KernelError::InvalidInput)?;
    let settings = options(config.interaction_body_max, budget.limit as usize, window)?;
    let backend = state::build_object_store(&cfg.source_store)?;
    let store = Storage::new(
        AuditBodies::new(&backend, installation, settings)
            .map_err(|_| invalid("invalid audit body settings"))?,
    );
    if let Some(seconds) = window {
        cleanup::start(workers, pool.clone(), store.clone(), seconds);
    }
    Ok(Some(store))
}

pub(crate) async fn command(args: &[String]) -> i32 {
    match execute(args).await {
        Ok(()) => 0,
        Err(KernelError::InvalidInput(reason)) => {
            eprintln!("{reason}");
            2
        }
        Err(_) => {
            eprintln!(
                "Audit body operation failed. Check the destination, database and sweep counters."
            );
            1
        }
    }
}

async fn execute(args: &[String]) -> Result<()> {
    let config = Config::from_env().map_err(|_| invalid("invalid Server settings"))?;
    let (cfg, destination) = target(&config)?;
    if !matches!(config.store, crate::config::StoreKind::Postgres) {
        return Err(invalid("audit-bodies requires PostgreSQL"));
    }
    let [action, rest @ ..] = args else {
        return Err(invalid(
            "audit-bodies provision | enable | inline | status | inventory RANGE_UUID | resume",
        ));
    };
    if !rest.is_empty() && action != "inventory" {
        return Err(invalid("unexpected audit-bodies arguments"));
    }
    let window = crate::recovery_window::seconds().map_err(KernelError::InvalidInput)?;
    if matches!(action.as_str(), "resume" | "enable") && window.is_none() {
        return Err(invalid(env::RECOVERY_WINDOW_DAYS.name));
    }
    let url = env::direct_database_url().unwrap_or_else(|| env::DATABASE_URL.text());
    let pool = PgPool::connect(&url).await.map_err(|_| unavailable())?;
    if action == "provision" {
        munarium_store_pg::interaction_bodies::register(&pool, &destination)
            .await
            .map_err(|_| unavailable())?;
    }
    let mut tx = pool.begin().await.map_err(|_| unavailable())?;
    let (installation, counter, provisioned, stopped): (Uuid, i64, bool, bool) =
        munarium_store_pg::interaction_bodies::lock(&mut tx, &destination)
            .await
            .map_err(|_| unavailable())?;
    let backend = state::build_object_store(&cfg.source_store)?;
    let store = AuditBodies::new(
        &backend,
        installation,
        options(
            config.interaction_body_max,
            crate::memory_plan::audit_pool(
                crate::body_budget::Budget::from_env()
                    .map_err(KernelError::InvalidInput)?
                    .limit,
            )
            .map_err(KernelError::InvalidInput)?
            .limit as usize,
            window,
        )?,
    )
    .map_err(|_| invalid("invalid audit body settings"))?;
    match action.as_str() {
        "provision" if !provisioned => {
            if store.initialize_counter().await.is_err() && store.counter().await != Ok(0) {
                return Err(unavailable());
            }
            munarium_store_pg::interaction_bodies::provision(&mut tx)
                .await
                .map_err(|_| unavailable())?;
        }
        "enable" | "inline" if provisioned => {
            munarium_store_pg::interaction_bodies::placement(&mut tx, action == "enable")
                .await
                .map_err(|_| unavailable())?;
        }
        "inventory" if provisioned => {
            let [id] = rest else {
                return Err(invalid("audit-bodies inventory RANGE_UUID"));
            };
            let range = Uuid::parse_str(id).map_err(|_| invalid("invalid audit range"))?;
            tx.commit().await.map_err(|_| unavailable())?;
            let inventory = tokio::sync::Mutex::new(
                munarium_store_pg::interaction_bodies::Inventory::new(&pool)
                    .await
                    .map_err(|_| unavailable())?,
            );
            store
                .visit_pages(range, |page| async {
                    inventory
                        .lock()
                        .await
                        .add(page)
                        .await
                        .map_err(|_| munarium_store_objects::audit_bodies::Error::Unavailable)
                })
                .await
                .map_err(|_| unavailable())?;
            let (bytes, missing) = inventory
                .into_inner()
                .totals(range)
                .await
                .map_err(|_| unavailable())?;
            println!("unreferenced_bytes={bytes} missing_objects={missing}");
            return if missing == 0 {
                Ok(())
            } else {
                Err(unavailable())
            };
        }
        "status" => println!(
            "database={counter} destination={:?} stopped={stopped}",
            store.counter().await.ok()
        ),
        "resume" if provisioned => {
            let actual = store.counter().await.map_err(|_| unavailable())?;
            if actual < counter as u64 {
                return Err(invalid("destination predates the database"));
            }
            let next = store
                .begin_sweep(actual)
                .await
                .map_err(|_| unavailable())?
                .number();
            munarium_store_pg::interaction_bodies::resume(
                &mut tx,
                i64::try_from(next).map_err(|_| unavailable())?,
            )
            .await
            .map_err(|_| unavailable())?;
        }
        _ => {
            return Err(invalid(
                "audit-bodies provision | enable | inline | status | inventory RANGE_UUID | resume",
            ))
        }
    }
    tx.commit().await.map_err(|_| unavailable())
}
