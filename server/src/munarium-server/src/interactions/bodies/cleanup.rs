// SPDX-License-Identifier: Apache-2.0
//! Only a later transaction can observe a committed detach. No policy
//! change can shorten a deadline that has already been recorded.
use super::{Duration, PgPool, Storage};
use munarium_store_objects::audit_bodies::AuditBodies;

pub(super) fn start(
    workers: &crate::lifecycle::Workers,
    pool: PgPool,
    store: Storage,
    window: f64,
) {
    workers.start(async move{
        loop{
            let wait=match sweep(&pool,&store,window).await{
                Ok(true)=>Duration::from_millis(100),
                Ok(false)=>Duration::from_secs(60),
                Err(_)=>{
                    tracing::warn!("Audit body cleanup paused. Check audit-bodies status and reconcile before resume.");
                    Duration::from_secs(60)
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
}

pub(super) async fn sweep(pool: &PgPool, store: &AuditBodies, window: f64) -> sqlx::Result<bool> {
    use munarium_store_pg::interaction_bodies as db;
    let Some((tx, prefix, counter)) = db::due(pool, window).await? else {
        return Ok(false);
    };
    let Ok(sweep) = store.begin_sweep(counter as u64).await else {
        db::stop(tx).await?;
        return Err(sqlx::Error::Protocol("sweep counter unavailable".into()));
    };
    let number = i64::try_from(sweep.number())
        .map_err(|_| sqlx::Error::Protocol("sweep counter full".into()))?;
    let Some((tx, rechecked)) = db::confirm(pool, tx, prefix, number, window).await? else {
        return Ok(false);
    };
    let page = sweep
        .delete_page(number as u64, prefix, 128)
        .await
        .map_err(|_| sqlx::Error::Protocol("audit prefix cleanup interrupted".into()))?;
    db::progress(
        tx,
        prefix,
        page.deleted as i64,
        store.settings().upload_timeout.as_secs_f64(),
        rechecked,
    )
    .await?;
    Ok(true)
}
