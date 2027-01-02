// SPDX-License-Identifier: Apache-2.0
//! A fresh marker per boot, outside every tenant directory. A heartbeat
//! acknowledges the exact set of markers read after the previous heartbeat.
use super::*;
use crate::config::SourceStoreConfig;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Instant,
};

const FILE: &str = "original-file-v1";
const PENDING: &str = "original-file-unmarked";
const WAIT: Duration = Duration::from_secs(30);
const UNPROVEN:&str="MUNARIUM_FILE_ROOT unproven: wait for older Servers to stop and all file Servers to read each other's markers";

#[derive(Default, Debug)]
pub(crate) struct Mount {
    observation: Mutex<Observation>,
    pub(crate) unavailable: Arc<AtomicBool>,
    access: Arc<Mutex<()>>,
}

#[derive(Default, Debug)]
struct Observation {
    own: bool,
    ever_marked: bool,
    joined: bool,
    acknowledged: Option<String>,
    missing: Option<Instant>,
    waiting: bool,
}

fn root(state: &AppState) -> Option<&Path> {
    match &state.config.source_store {
        SourceStoreConfig::File { root } => Some(Path::new(root)),
        _ => None,
    }
}

impl Mount {
    fn get(&self) -> std::sync::MutexGuard<'_, Observation> {
        self.observation.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(super) fn advertise(state: &AppState, caps: &mut Vec<String>) {
    if root(state).is_some() {
        let observed = state.fleet.mount.get();
        if observed.own {
            caps.push(FILE.into());
            caps.extend(observed.acknowledged.clone());
        } else {
            caps.push(PENDING.into());
        }
    }
}

fn path(root: &Path, id: &str) -> Option<PathBuf> {
    let boot = id.strip_prefix("r-")?.parse::<uuid::Uuid>().ok()?;
    Some(root.join(format!(".munarium-root-{}", boot.simple())))
}

fn read_marker(root: &Path, id: &str) -> std::io::Result<()> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid file marker");
    let file = path(root, id).ok_or_else(invalid)?;
    let meta = fs::symlink_metadata(&file)?;
    let mut bytes = [0; 64];
    if !meta.is_file() || meta.len() != id.len() as u64 || id.len() > bytes.len() {
        return Err(invalid());
    }
    fs::File::open(file)?.read_exact(&mut bytes[..id.len()])?;
    if &bytes[..id.len()] != id.as_bytes() {
        return Err(invalid());
    }
    Ok(())
}

fn visible(root: &Path, id: &str) -> bool {
    read_marker(root, id).is_ok()
}

// A timeout cannot cancel a blocked file system call. Keep at most one
// in flight per Server, including across subsequent heartbeats.
async fn access<T: Send + 'static>(
    mount: &Mount,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let gate = mount.access.clone();
    let task = tokio::task::spawn_blocking(move || {
        let _guard = gate.try_lock().ok()?;
        Some(work())
    });
    tokio::time::timeout(READ_TIMEOUT, task).await.ok()?.ok()?
}

fn create(root: &Path, id: &str) -> std::io::Result<()> {
    let file = path(root, id).ok_or(std::io::ErrorKind::InvalidInput)?;
    match fs::symlink_metadata(&file) {
        // Repair only this boot's incomplete marker.
        Ok(meta) if meta.is_file() && meta.len() < id.len() as u64 => fs::remove_file(&file)?,
        Ok(_) => return read_marker(root, id),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut out = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&file)?;
    out.write_all(id.as_bytes())?;
    out.flush()?;
    drop(out);
    read_marker(root, id)
}

pub(super) async fn prepare(state: &AppState) {
    let Some(root) = root(state).map(Path::to_owned) else {
        return;
    };
    let id = state.fleet.replica_id.clone();
    let mount = &state.fleet.mount;
    let marker = access(mount, move || create(&root, &id))
        .await
        .unwrap_or_else(|| Err(std::io::ErrorKind::TimedOut.into()));
    let own = marker.is_ok();
    let mut observed = mount.get();
    if !observed.joined {
        mount.unavailable.store(true, Ordering::Relaxed)
    }
    if let Err(error) = marker {
        observed.acknowledged = None;
        if observed.own || !observed.waiting {
            tracing::warn!(instance=%state.config.instance_id,%error,"MUNARIUM_FILE_ROOT marker cannot be written and read back");
        }
    }
    observed.own = own;
    observed.ever_marked |= own;
}

pub(super) async fn remove(state: &AppState) {
    let Some(root) = root(state).map(Path::to_owned) else {
        return;
    };
    let id = state.fleet.replica_id.clone();
    access(&state.fleet.mount, move || {
        if visible(&root, &id) {
            if let Some(file) = path(&root, &id) {
                let _ = fs::remove_file(file);
            }
        }
    })
    .await;
}

use munarium_store_pg::fleet::{file_peers as peers, FilePeer as Peer};
#[derive(Default)]
struct View {
    unfinished: bool,
    digest: String,
    legacy: bool,
    confirmed: bool,
    missing: Option<String>,
    later: Option<String>,
}

fn inspect(rows: Vec<Peer>, root: &Path, me: Option<&str>) -> View {
    let mut view = View::default();
    let mut earlier = true;
    let mut digest = Sha256::new();
    let mut peers = Vec::new();
    for (id, instance, caps) in rows {
        if !caps
            .iter()
            .any(|c| c == munarium_store_pg::original_writers::CAPABILITY)
            || caps.iter().any(|c| c == PENDING)
        {
            view.legacy = true;
        }
        if caps.iter().any(|c| c == FILE) {
            if !visible(root, &id) {
                let message = format!("{instance} ({id})");
                if earlier {
                    view.missing = Some(message)
                } else {
                    view.later = Some(message)
                }
            }
            digest.update(id.as_bytes());
            peers.push(caps);
        }
        if me == Some(id.as_str()) {
            earlier = false
        }
    }
    view.digest = format!("original-mount-read-{:x}", digest.finalize());
    view.confirmed = peers.iter().all(|caps| caps.contains(&view.digest));
    view
}

/// The command reads the same markers and requires reciprocal visibility.
/// No peers is normal for isolated rehearsal.
pub(crate) async fn require(
    pool: &sqlx::PgPool,
    root: &Path,
    grace: i64,
) -> std::result::Result<(), &'static str> {
    let rows = peers(pool, grace).await.ok_or(UNPROVEN)?;
    let root = root.to_owned();
    let view = access(&Mount::default(), move || inspect(rows, &root, None))
        .await
        .ok_or(UNPROVEN)?;
    if view.legacy || view.missing.is_some() || !view.confirmed {
        return Err(UNPROVEN);
    }
    Ok(())
}

pub(super) async fn observe(state: &AppState, upkeep: &sqlx::PgPool) {
    let Some(root) = root(state).map(Path::to_owned) else {
        return;
    };
    let mount = &state.fleet.mount;
    let id = state.fleet.replica_id.clone();
    let Some(rows) = peers(upkeep, 0)
        .await
        .filter(|rows| rows.iter().any(|row| row.0 == id))
    else {
        let mut observed = mount.get();
        observed.acknowledged = None;
        observed.missing = None;
        return;
    };
    let earlier = rows
        .iter()
        .take_while(|row| row.0 != id)
        .find(|row| row.2.iter().any(|c| c == FILE))
        .map(|(id, instance, _)| format!("{instance} ({id})"));
    let view = access(mount, move || inspect(rows, &root, Some(&id)))
        .await
        .unwrap_or_else(|| View {
            unfinished: true,
            missing: earlier,
            ..Default::default()
        });
    update(
        mount,
        &state.config.instance_id,
        &state.fleet.replica_id,
        view,
        Instant::now(),
    );
}

fn update(mount: &Mount, instance: &str, replica: &str, view: View, now: Instant) {
    let mut observed = mount.get();
    observed.acknowledged = None;
    if view.unfinished {
        tracing::warn!(%instance,%replica,"MUNARIUM_FILE_ROOT marker check timed out");
        // Timeouts never complete the first check or clear an earlier failure.
        // Only a later replica can lose readiness over a peer.
        if !observed.joined || view.missing.is_none() {
            return;
        }
    }
    if view.legacy && !observed.waiting {
        tracing::warn!("{UNPROVEN}");
    }
    observed.waiting = view.legacy;
    if let Some(peer) = view
        .missing
        .filter(|_| view.unfinished || observed.ever_marked)
    {
        let first = *observed.missing.get_or_insert(now);
        if now.saturating_duration_since(first) >= WAIT || !observed.joined {
            mount.unavailable.store(true, Ordering::Relaxed);
            tracing::error!(%instance,%replica,%peer,"MUNARIUM_FILE_ROOT marker missing, Server is unready");
        }
        return;
    }
    if let Some(peer) = view.later {
        tracing::error!(%instance,%replica,%peer,"MUNARIUM_FILE_ROOT cannot see newer Server marker, check both directories");
    } else if observed.own {
        observed.acknowledged = Some(view.digest);
    }
    if observed.missing.take().is_some() {
        tracing::info!("MUNARIUM_FILE_ROOT marker check recovered");
    }
    observed.joined = true;
    mount.unavailable.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::FromRef;

    #[test]
    fn an_unfinished_first_check_never_admits_a_replica() {
        let mount = Mount::default();
        mount.unavailable.store(true, Ordering::Relaxed);
        let now = Instant::now();
        update(
            &mount,
            "new",
            "b",
            View {
                unfinished: true,
                ..View::default()
            },
            now,
        );
        assert!(!mount.get().joined && mount.unavailable.load(Ordering::Relaxed));
        update(
            &mount,
            "new",
            "b",
            View {
                legacy: true,
                ..View::default()
            },
            now,
        );
        assert!(!mount.unavailable.load(Ordering::Relaxed));
    }

    #[test]
    fn a_later_replica_keeps_the_deadline_when_its_own_marker_fails() {
        let mount = Mount::default();
        mount.get().ever_marked = true;
        mount.get().own = true;
        let now = Instant::now();
        let check = |unfinished, when| {
            update(
                &mount,
                "new",
                "b",
                View {
                    unfinished,
                    missing: Some("old (a)".into()),
                    ..View::default()
                },
                when,
            )
        };
        update(&mount, "new", "b", View::default(), now);
        check(false, now);
        assert!(!mount.unavailable.load(Ordering::Relaxed));
        mount.get().own = false;
        check(true, now + WAIT);
        assert!(mount.unavailable.load(Ordering::Relaxed));
        check(false, now + WAIT);
        assert!(mount.unavailable.load(Ordering::Relaxed));
        update(&mount, "new", "b", View::default(), now + WAIT);
        assert!(!mount.unavailable.load(Ordering::Relaxed));
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn shared_files_survive_a_rollout_and_recover_after_a_missing_marker() {
        let (_db, mut cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        cfg.source_store = SourceStoreConfig::File {
            root: dir.path().to_string_lossy().into_owned(),
        };
        let a = AppState::new(cfg.clone()).await.unwrap();
        let b = AppState::new(cfg.clone()).await.unwrap();
        let pool = a.pg_pool().unwrap();
        let upkeep = a.upkeep_pool().unwrap();
        let ready = crate::state::Readiness::from_ref(&a);
        crate::replica_fleet::join(&a).await.unwrap();
        crate::replica_fleet::join(&b).await.unwrap();
        assert!(require(pool, dir.path(), 0).await.is_err());
        crate::replica_fleet::beat(&a).await.unwrap();
        crate::replica_fleet::beat(&b).await.unwrap();
        crate::replica_fleet::beat(&a).await.unwrap();
        require(pool, dir.path(), 0).await.unwrap();
        let own = path(dir.path(), &a.fleet.replica_id).unwrap();
        fs::write(&own, []).unwrap();
        crate::replica_fleet::beat(&a).await.unwrap();
        assert!(visible(dir.path(), &a.fleet.replica_id));
        sqlx::query("UPDATE server_replica_heartbeats SET capabilities='{}' WHERE replica_id=$1")
            .bind(&b.fleet.replica_id)
            .execute(pool)
            .await
            .unwrap();
        observe(&a, upkeep).await;
        assert!(ready.ready().await);
        assert!(require(pool, dir.path(), 0).await.is_err());
        crate::replica_fleet::beat(&b).await.unwrap();
        let blocked = path(dir.path(), &b.fleet.replica_id).unwrap();
        fs::remove_file(&blocked).unwrap();
        fs::create_dir(&blocked).unwrap();
        crate::replica_fleet::beat(&b).await.unwrap();
        assert!(!crate::replica_fleet::capabilities(&b)
            .iter()
            .any(|cap| cap == FILE));
        observe(&a, upkeep).await;
        assert!(ready.ready().await);
        assert!(require(pool, dir.path(), 0).await.is_err());
        fs::remove_dir(&blocked).unwrap();
        crate::replica_fleet::beat(&b).await.unwrap();
        let other = tempfile::tempdir().unwrap();
        cfg.source_store = SourceStoreConfig::File {
            root: other.path().to_string_lossy().into_owned(),
        };
        let c = AppState::new(cfg).await.unwrap();
        crate::replica_fleet::join(&c).await.unwrap();
        observe(&a, upkeep).await;
        assert!(ready.ready().await);
        let newer = crate::state::Readiness::from_ref(&c);
        assert!(!newer.ready().await);
        let view = inspect(
            peers(upkeep, 0).await.unwrap(),
            dir.path(),
            Some(&a.fleet.replica_id),
        );
        update(
            &a.fleet.mount,
            &a.config.instance_id,
            &a.fleet.replica_id,
            view,
            Instant::now() + WAIT,
        );
        assert!(ready.ready().await);
        let unavailable = munarium_store_pg::upkeep::pool(pool);
        unavailable.close().await;
        observe(&a, &unavailable).await;
        assert!(ready.ready().await);
        assert!(require(pool, dir.path(), 0).await.is_err());
        crate::replica_fleet::sign_off(&a).await;
        crate::replica_fleet::sign_off(&b).await;
        observe(&c, c.upkeep_pool().unwrap()).await;
        assert!(newer.ready().await);
        crate::replica_fleet::sign_off(&c).await;
        assert!(!visible(dir.path(), &a.fleet.replica_id));
    }
}
