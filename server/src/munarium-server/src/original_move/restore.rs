// SPDX-License-Identifier: Apache-2.0
//! Compare a restored, isolated store before changing its recorded address.
//! Both the original and replacement must stay offline until the check ends.
use super::*;
use crate::config::{source_store_from_env, StoreKind};
use munarium_core::sources::SourceDigest;
use munarium_store_pg::{original_restore as db, original_switch::required_marker};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use switch::Destination;

const HELP: &str = "originals restore --move UUID [--abandon INTERRUPTED_UUID] --parallelism N [--declared-by NAME --holds FILE --exceptions FILE]";
const DIFFERENT: &str =
    "restore comparison failed. Repair the listed objects and repeat with the same pause ID";

type Id = (String, String, String);

struct Plan {
    abandon: Option<Uuid>,
    actor: String,
    parallelism: usize,
    records: Vec<db::Declaration>,
    holds: std::collections::HashSet<Id>,
    exceptions: std::collections::HashMap<Id, String>,
    absent: std::collections::HashSet<Id>,
    protected: std::collections::HashSet<(String, String)>,
}

fn identity(i: &Item) -> Id {
    (i.tenant.clone(), i.kind.clone(), i.id.clone())
}
impl Plan {
    fn new(actor: String, parallelism: usize) -> Self {
        Self {
            abandon: None,
            actor,
            parallelism,
            records: Vec::new(),
            holds: Default::default(),
            exceptions: Default::default(),
            absent: Default::default(),
            protected: Default::default(),
        }
    }
    fn read(&mut self, file: &str, holds: bool) -> Result<()> {
        use std::io::BufRead;
        if self.actor.trim().is_empty()
            || self.actor.len() > 256
            || self.actor.chars().any(char::is_control)
        {
            return Err(HELP);
        }
        let f = std::fs::File::open(file).map_err(|_| "cannot open declaration file")?;
        for (n, line) in std::io::BufReader::new(f).lines().enumerate() {
            let line = line.map_err(|_| "cannot read declarations")?;
            let fields: Vec<_> = line.split('\t').collect();
            let (t, k, id, r) = match fields.as_slice() {
                [t, k, id] if holds => (*t, *k, *id, "hold"),
                [t, k, id, r] if !holds && matches!(*r, "erased" | "lost") => (*t, *k, *id, *r),
                _ => {
                    eprintln!("invalid declaration at line {}", n + 1);
                    return Err(HELP);
                }
            };
            if !matches!(k, "source" | "evidence") || t.is_empty() || id.is_empty() {
                return Err(HELP);
            }
            let key = (t.to_owned(), k.to_owned(), id.to_owned());
            let duplicate = if holds {
                !self.holds.insert(key)
            } else {
                self.exceptions.insert(key, r.to_owned()).is_some()
            };
            if duplicate {
                return Err("duplicate declaration");
            }
            self.records.push(db::Declaration {
                tenant: t.to_owned(),
                kind: k.to_owned(),
                id: id.to_owned(),
                reason: r.to_owned(),
            });
        }
        Ok(())
    }
}

// Listing errors from an object adapter may omit the failing subdirectory.
// Inspect local roots separately and refuse unreadable or staged entries.
fn inspect_root(root: &std::path::Path) -> Result<()> {
    let mut dirs = vec![root.to_owned()];
    while let Some(path) = dirs.pop() {
        let problem = |e: std::io::Error| {
            eprintln!(
                "cannot inspect {path:?} ({e}). Grant read and traversal access and retry restore."
            );
            "incomplete restored file listing"
        };
        for entry in std::fs::read_dir(&path).map_err(problem)? {
            let entry = entry.map_err(problem)?;
            let kind = entry.file_type().map_err(problem)?;
            if kind.is_dir() {
                dirs.push(entry.path())
            } else if !kind.is_file()
                || entry
                    .file_name()
                    .to_string_lossy()
                    .rsplit_once('#')
                    .is_some_and(|(_, suffix)| {
                        !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
                    })
            {
                eprintln!("unexpected file or staged upload {:?}", entry.path());
                return Err(DIFFERENT);
            }
        }
    }
    Ok(())
}

pub(super) async fn execute(args: &[String]) -> Result<()> {
    let mut flags = crate::replica_fleet::flags(args).map_err(|_| HELP)?;
    let id = flags
        .remove("move")
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|v| !v.is_nil())
        .ok_or(HELP)?;
    let jobs = flags
        .remove("parallelism")
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .ok_or(HELP)?;
    let mut plan = Plan::new(flags.remove("declared-by").unwrap_or_default(), jobs);
    if let Some(id) = flags.remove("abandon") {
        plan.abandon = Some(
            id.parse::<Uuid>()
                .ok()
                .filter(|v| !v.is_nil())
                .ok_or(HELP)?,
        );
    }
    if let Some(file) = flags.remove("holds") {
        plan.read(&file, true)?
    }
    if let Some(file) = flags.remove("exceptions") {
        plan.read(&file, false)?
    }
    if !flags.is_empty() {
        return Err(HELP);
    }
    let cfg =
        source_store_from_env(StoreKind::Postgres).map_err(|_| "check restored source settings")?;
    if let crate::config::SourceStoreConfig::File { root } = &cfg {
        inspect_root(std::path::Path::new(root))?;
    }
    let pool = connect(connections(jobs)?).await?;
    let store = switch::open(&cfg, &pool)?;
    if plan.abandon.is_none() && matches!(store, Destination::Pg(_)) {
        return Err("PostgreSQL has no external store address");
    };
    run_restore(
        &Catalog {
            id,
            pass: Uuid::new_v4(),
            pool,
            copy: false,
        },
        &Arc::new(store),
        plan,
    )
    .await
}

#[cfg(test)]
pub(super) async fn abandon_to_pg(c: &Catalog, interrupted: Uuid) -> Result<()> {
    let mut plan = Plan::new(String::new(), 2);
    plan.abandon = Some(interrupted);
    let store = Arc::new(switch::open(
        &crate::config::SourceStoreConfig::Pg,
        &c.pool,
    )?);
    run_restore(c, &store, plan).await
}

async fn run_restore(c: &Catalog, store: &Arc<Destination>, mut plan: Plan) -> Result<()> {
    let new = store.store_identity();
    let old = if let Some(prior) = plan.abandon {
        let Some(old) = db::abandon(c, prior, new, store.backend_id()).await? else {
            println!("recovery={} already committed", c.id);
            return Ok(());
        };
        old
    } else {
        db::start(c, new, store.backend_id()).await?
    };
    let result = async {
        let mut incorrect = false;
        for chunk in plan.records.chunks(256) {
            for id in db::invalid(c, chunk).await? {
                eprintln!("unknown, purged, pending or held object {id:?}");
                incorrect = true;
            }
        }
        for (id, reason) in &plan.exceptions {
            if reason == "erased" && plan.holds.contains(id) {
                eprintln!("erasure conflicts with a new hold {id:?}");
                incorrect = true;
            }
        }
        if incorrect {
            return Err(DIFFERENT);
        }
        let marker = required_marker(&c.pool, &old).await?;
        db::compatible(c, &old, new).await?;
        compare(c, store, marker.as_deref(), &old, &mut plan).await?;
        db::prepare(c, &old, new, store.backend_id(), marker.as_deref()).await?;
        record(c, store, &plan, old != new).await?;
        db::finish(c, &old, new, &plan.actor, &plan.records).await
    }
    .await;
    if let Err(reason) = result {
        if plan.abandon.is_none() {
            db::cancel(c).await?;
        }
        return Err(reason);
    }
    println!(
        "restore={} old_store={} new_store={} writes=paused",
        c.id, old, new
    );
    Ok(())
}

#[derive(Default)]
struct Listing {
    objects: AtomicU64,
    leftovers: AtomicU64,
    bytes: AtomicU64,
    blocked: AtomicU64,
}

impl Listing {
    async fn page(
        &self,
        c: &Catalog,
        store: &Destination,
        names: Vec<String>,
        unchanged: bool,
        plan: &Plan,
    ) -> Result<()> {
        self.objects.fetch_add(names.len() as u64, Relaxed);
        let mut keys = Vec::new();
        let mut lengths = Vec::new();
        for name in db::extras(c, names).await? {
            if let Some((mut key, bytes_len, sha256)) =
                inspect_leftover(store, &name, unchanged).await
            {
                // Empty objects match only by path.
                key.content_hash = if bytes_len == 0 {
                    String::new()
                } else {
                    sha256
                };
                if bytes_len != 0
                    && plan
                        .protected
                        .contains(&(key.tenant.clone(), key.content_hash.clone()))
                {
                    self.refuse(&name);
                    continue;
                }
                keys.push(key);
                lengths.push(bytes_len);
                continue;
            }
            self.refuse(&name);
        }
        if !keys.is_empty() {
            let named = db::referenced(c, &keys)
                .await?
                .into_iter()
                .map(|(name, blocked, readable)| (name, (blocked, readable)))
                .collect::<std::collections::HashMap<_, _>>();
            for (key, len) in keys.iter().zip(lengths) {
                let name = key.blob_name();
                let (blocked, readable) = named.get(&name).copied().unwrap_or_default();
                if blocked {
                    self.refuse(&name);
                } else {
                    let detail = if readable {
                        " bytes equal a readable original"
                    } else {
                        ""
                    };
                    eprintln!("unreferenced object {name:?} bytes={len}{detail}");
                    self.leftovers.fetch_add(1, Relaxed);
                    self.bytes.fetch_add(len, Relaxed);
                }
            }
        }
        Ok(())
    }

    fn refuse(&self, name: &str) {
        eprintln!("unexpected or referenced object {name:?}");
        self.blocked.fetch_add(1, Relaxed);
    }

    fn finish(&self, expected: Option<u64>) -> Result<()> {
        let unreferenced = self.leftovers.load(Relaxed);
        if unreferenced != 0 {
            eprintln!("unreferenced={unreferenced} bytes={} Compare this list with erasures after the restore point. Nothing was deleted.",self.bytes.load(Relaxed));
        }
        if self.blocked.load(Relaxed) != 0
            || expected != Some(self.objects.load(Relaxed) - unreferenced)
        {
            return Err(DIFFERENT);
        }
        Ok(())
    }
}

async fn inspect_leftover(
    store: &Destination,
    name: &str,
    unchanged: bool,
) -> Option<(SourceKey, u64, String)> {
    if !unchanged {
        return None;
    }
    let (tenant, path) = name.split_once('/')?;
    let key = SourceKey::new(tenant, path, "").ok()?;
    let SourceDigest::Complete { bytes_len, sha256 } = store.digest(&key).await.ok()? else {
        return None;
    };
    Some((key, bytes_len, sha256))
}
async fn compare(
    c: &Catalog,
    store: &Arc<Destination>,
    marker: Option<&str>,
    old: &str,
    plan: &mut Plan,
) -> Result<()> {
    let listing = &Listing::default();
    let same = plan.abandon.is_some() && old == store.store_identity();
    let Destination::Objects(objects) = store.as_ref() else {
        let expected = verify(c, store, old, plan).await?;
        let mut after = (String::new(), String::new());
        loop {
            let keys = db::pg_keys(&c.pool, &after).await?;
            let Some(last) = keys.last() else { break };
            after = last.clone();
            let mut names = Vec::new();
            for (tenant, name) in keys {
                if name.split_once('/').map(|pair| pair.0) != Some(tenant.as_str()) {
                    listing.refuse(&name);
                } else {
                    names.push(name);
                }
            }
            listing.page(c, store, names, same, plan).await?;
        }
        return listing.finish(expected);
    };
    match marker {
        Some(value) => objects.check_move_target(value, false).await.map_err(|_| {
            "missing or different munarium-original-move marker. Restore the matching marker"
        })?,
        None if objects
            .has_move_marker()
            .await
            .map_err(|_| "cannot inspect move marker")? =>
        {
            return Err("unexpected munarium-original-move marker. Restore into a fresh container")
        }
        None => {}
    }
    let expected = verify(c, store, old, plan).await?;
    let proven = same && marker.is_some();
    let plan = &*plan;
    objects
        .visit_move_keys(|mut names| async move {
            if store.backend_id() == "file" {
                names.retain(|n| {
                    !n.strip_prefix(".munarium-root-")
                        .is_some_and(|id| id.len() == 32 && Uuid::parse_str(id).is_ok())
                });
            }
            listing.page(c, store, names, proven, plan).await.is_ok()
        })
        .await
        .map_err(|_| "cannot compare restored listing with catalog")?;
    listing.finish(expected)
}

enum Finding {
    Present,
    Missing,
    Different,
}
async fn inspect(store: Arc<Destination>, i: Item) -> Result<(Item, Finding)> {
    let key = i.key(store.backend_id())?;
    let found = match store.digest(&key).await {
        Ok(SourceDigest::Complete { bytes_len, sha256 })
            if bytes_len == i.len as u64 && sha256 == i.hash =>
        {
            Finding::Present
        }
        Err(munarium_core::KernelError::NotFound { .. }) => Finding::Missing,
        _ => Finding::Different,
    };
    Ok((i, found))
}

async fn verify(
    c: &Catalog,
    store: &Arc<Destination>,
    old: &str,
    plan: &mut Plan,
) -> Result<Option<u64>> {
    let mut seen = 0;
    let mut expired = 0;
    let mut valid = true;
    let mut matched = 0;
    for kind in ["source", "evidence"] {
        let mut after = (String::new(), String::new());
        loop {
            let items = c.page(kind, &after, store.backend_id()).await?;
            let Some(last) = items.last() else { break };
            after = (last.tenant.clone(), last.id.clone());
            let mut items = items.into_iter().filter(|i| !i.purged);
            let mut jobs = JoinSet::new();
            loop {
                while jobs.len() < plan.parallelism {
                    let Some(i) = items.next() else { break };
                    jobs.spawn(inspect(store.clone(), i));
                }
                let Some(task) = jobs.join_next().await else {
                    break;
                };
                let (i, finding) = task.map_err(|_| "comparison interrupted")??;
                let id = identity(&i);
                let reason = plan.exceptions.get(&id).map(String::as_str);
                let new_hold = plan.holds.contains(&id);
                // Declarations become visible in the catalog only at publication.
                if i.len > 0 && (new_hold || reason.is_some()) {
                    plan.protected.insert((i.tenant.clone(), i.hash.clone()));
                }
                let held = i.held || new_hold;
                matched += usize::from(new_hold) + usize::from(reason.is_some());
                if plan.abandon.is_none() && !i.denied && i.backend != store.backend_id() {
                    eprintln!("different backend {:?} {:?}", i.tenant, i.path);
                    valid = false;
                }
                match finding {
                    Finding::Present => {
                        seen += 1;
                        if reason.is_some() {
                            eprintln!(
                                "declared missing but present {:?} {:?} {:?}",
                                i.tenant, i.id, i.path
                            );
                            valid = false
                        }
                    }
                    Finding::Different => {
                        eprintln!("different or unreadable object {:?} {:?}", i.tenant, i.path);
                        valid = false
                    }
                    Finding::Missing => {
                        let prior = if reason.is_none() && !i.pending {
                            db::prior(c, &i)
                                .await
                                .map_err(|_| "cannot check earlier declaration")?
                        } else {
                            None
                        };
                        let mut reason = reason.or(prior.as_deref());
                        if plan.abandon.is_some()
                            && reason.is_none()
                            && !held
                            && i.kind == "evidence"
                            && db::authorized_delete(c, &i).await?
                        {
                            reason = Some("authorized DELETE");
                        }
                        let permitted = match reason {
                            Some("erased" | "authorized DELETE") => !held,
                            Some("lost") => true,
                            _ if i.denied => {
                                !held || db::elsewhere(c, &i, old, store.store_identity()).await?
                            }
                            _ if i.pending => !i.spent && !held,
                            _ if plan.abandon.is_some() => false,
                            _ if i.expired && !held => {
                                expired += 1;
                                true
                            }
                            _ => false,
                        };
                        if i.denied || !permitted || !i.pending {
                            eprintln!(
                                "{}\t{}\t{}\t{}",
                                i.tenant,
                                i.kind,
                                i.id,
                                reason.unwrap_or(if i.denied {
                                    "denied"
                                } else if permitted {
                                    "expired"
                                } else {
                                    "lost"
                                })
                            );
                        }
                        if !permitted {
                            if held {
                                eprintln!(
                                    "held object {:?} cannot be declared erased or skipped",
                                    i.id
                                )
                            }
                            valid = false
                        }
                        plan.absent.insert(id);
                    }
                }
            }
            println!(
                "checked={} absent={} due_without_bytes={expired}",
                seen + plan.absent.len() as u64,
                plan.absent.len()
            );
        }
    }
    if matched != plan.records.len() {
        return Err("declaration names an unknown or purged object");
    }
    Ok(valid.then_some(seen))
}

async fn record(c: &Catalog, store: &Destination, plan: &Plan, changed_store: bool) -> Result<()> {
    for kind in ["source", "evidence"] {
        let mut after = (String::new(), String::new());
        loop {
            let items = c.page(kind, &after, store.backend_id()).await?;
            let Some(last) = items.last() else { break };
            after = (last.tenant.clone(), last.id.clone());
            let mut batch = Vec::new();
            for i in &items {
                if i.purged || plan.absent.contains(&identity(i)) {
                    continue;
                }
                let key = i.key(store.backend_id())?;
                batch.push((
                    i,
                    if i.denied {
                        String::new()
                    } else {
                        match store {
                            Destination::Pg(_) => format!("pg://source_blobs/{}", key.blob_name()),
                            Destination::Objects(s) => s.recorded_uri(&key),
                        }
                    },
                ));
            }
            db::record_page(c, &batch, store.backend_id(), changed_store).await?
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::SourceStoreConfig,
        replica_fleet::{join, sign_off},
        state::AppState,
    };
    use munarium_store_pg::original_writers::{control, Action};

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn restore_checks_every_copy_and_fences_restarts_until_retry() {
        let (_db, mut config) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        config.source_store = SourceStoreConfig::File {
            root: first.path().to_str().unwrap().to_owned(),
        };
        let app = AppState::new(config).await.unwrap();
        let pool = app.pg_pool().unwrap();
        let old = app.source_store().store_identity();
        let open = |dir: &tempfile::TempDir| {
            let root = dir.path().to_str().unwrap();
            ObjectSourceStore::local(root)
                .unwrap()
                .with_move_identity(switch::identity(&SourceStoreConfig::File {
                    root: root.into(),
                }))
        };
        let new = Arc::new(Destination::Objects(open(&second)));
        let original = Arc::new(Destination::Objects(open(&first)));
        let prior = Uuid::new_v4();
        let marker = Uuid::new_v4();
        let token = format!("{prior}:{marker}");
        let hash = format!("{:x}", Sha256::digest(b"hello"));
        let key = SourceKey::new("demo", "document", &hash).unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
            VALUES('demo',$1,'document',$2,'text/plain','file:test','file',5)")
            .bind(key.source_id()).bind(&hash).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO original_moves(move_id,source_identity,target_identity,initialized,marker)
             VALUES($1,'pg',$2,true,$3)",
        )
        .bind(prior)
        .bind(old)
        .bind(marker)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds,closed_at)
             VALUES($1,'pg','file','active',3600,now())").bind(prior).execute(pool).await.unwrap();
        sqlx::query("UPDATE original_write_gate SET active_store=$1")
            .bind(old)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type)
            SELECT $1,'demo','source',$2,l,'document',5,$3,'text/plain' FROM unnest(ARRAY['source','target']) l")
            .bind(prior).bind(key.source_id()).bind(&hash).execute(pool).await.unwrap();
        let attempt = |id| Catalog {
            id,
            pass: Uuid::new_v4(),
            pool: pool.clone(),
            copy: false,
        };
        let id = Uuid::new_v4();
        assert!(run_restore(&attempt(id), &new, Plan::new(String::new(), 4))
            .await
            .is_err());
        control(pool, Action::Pause(id)).await.unwrap();
        assert!(run_restore(&attempt(id), &new, Plan::new(String::new(), 4))
            .await
            .is_err());
        new.marker(&token, true).await.unwrap();
        assert_eq!(
            run_restore(&attempt(id), &new, Plan::new(String::new(), 4)).await,
            Err(DIFFERENT)
        );
        new.put(&key, "text/plain", b"wrong").await.unwrap();
        assert_eq!(
            run_restore(&attempt(id), &new, Plan::new(String::new(), 4)).await,
            Err(DIFFERENT)
        );
        let active = || {
            sqlx::query_scalar::<_, String>("SELECT active_store FROM original_write_gate")
                .fetch_one(pool)
        };
        assert_eq!(active().await.unwrap(), old);
        new.put(&key, "text/plain", b"hello").await.unwrap();
        let extra = SourceKey::new("demo", "unexpected", &hash).unwrap();
        new.put(&extra, "text/plain", b"hello").await.unwrap();
        assert_eq!(
            run_restore(&attempt(id), &new, Plan::new(String::new(), 4)).await,
            Err(DIFFERENT)
        );
        assert!(new.exists(&extra).await.unwrap());
        new.delete(&extra).await.unwrap();
        std::fs::write(first.path().join("munarium-original-move"), &token).unwrap();
        join(&app).await.unwrap();
        assert!(run_restore(&attempt(id), &new, Plan::new(String::new(), 4))
            .await
            .is_err());
        sign_off(&app).await;
        let interrupted = attempt(id);
        db::start(&interrupted, new.store_identity(), "file")
            .await
            .unwrap();
        assert!(join(&app).await.is_err());
        assert!(control(pool, Action::Resume(id)).await.is_err());
        assert_eq!(active().await.unwrap(), old);
        run_restore(&attempt(id), &new, Plan::new(String::new(), 4))
            .await
            .unwrap();
        assert_eq!(active().await.unwrap(), new.store_identity());
        assert_eq!(
            required_marker(pool, new.store_identity()).await.unwrap(),
            Some(token.clone())
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM original_move_locations WHERE retired_at IS NULL"
            )
            .fetch_one(pool)
            .await
            .unwrap(),
            4
        );
        assert!(db::finish(&interrupted, old, new.store_identity(), "", &[])
            .await
            .is_err());
        control(pool, Action::Resume(id)).await.unwrap();
        let back = Uuid::new_v4();
        control(pool, Action::Pause(back)).await.unwrap();

        // A path on the former store with no counterpart cannot be merged.
        sqlx::query("INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type)
             VALUES($1,'demo','source','other','target','other',5,$2,'text/plain')")
          .bind(prior).bind(&hash).execute(pool).await.unwrap();
        assert!(db::compatible(&attempt(back), new.store_identity(), old)
            .await
            .is_err());
        sqlx::query("UPDATE original_move_locations SET retired_at=now() WHERE move_id=$1 AND tenant_id='demo' AND object_id='other'")
          .bind(prior).execute(pool).await.unwrap();
        original.put(&key, "text/plain", b"hello").await.unwrap();
        run_restore(&attempt(back), &original, Plan::new(String::new(), 4))
            .await
            .unwrap();
        assert_eq!(active().await.unwrap(), old);
        control(pool, Action::Resume(back)).await.unwrap();
        join(&app).await.unwrap();
        sign_off(&app).await;
        let next = Uuid::new_v4();
        control(pool, Action::Pause(next)).await.unwrap();
        let mut m = crate::evidence_routes::tests::manifest(0, &[]);
        m["tenant"] = "demo".into();
        m["bytes_len"] = 5.into();
        m["artifact_hash"] = format!("sha256:{hash}").into();
        sqlx::query("INSERT INTO evidence_artifacts(tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,
            artifact_hash,bytes_len,media_type,kind,access_level,blob_path,expires_at)
            VALUES('demo','due','committed',$1,'due','b',$2,5,'text/plain','table',0,'evidence/due',now()-interval '1 day')")
            .bind(m).bind(format!("sha256:{hash}")).execute(pool).await.unwrap();
        let mut plan = Plan::new("operator".into(), 2);
        assert_eq!(
            verify(&attempt(next), &new, old, &mut plan).await.unwrap(),
            Some(1)
        );
        sqlx::query("UPDATE evidence_artifacts SET legal_hold=true WHERE tenant_id='demo' AND evidence_id='due'").execute(pool).await.unwrap();
        assert_eq!(
            verify(&attempt(next), &new, old, &mut plan).await.unwrap(),
            None
        );
        let lost = SourceKey::new("demo", "lost", &hash).unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
          VALUES('demo',$1,'lost',$2,'text/plain','file:test','file',5)")
            .bind(lost.source_id()).bind(&hash).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO source_retention(tenant_id,source_id,path,denied,hold)
            VALUES('demo',$1,'lost',true,true)",
        )
        .bind(lost.source_id())
        .execute(pool)
        .await
        .unwrap();
        let mut list = tempfile::NamedTempFile::new().unwrap();
        use std::io::Write;
        writeln!(list, "demo\tevidence\tdue\tlost").unwrap();
        plan.read(list.path().to_str().unwrap(), false).unwrap();
        assert_eq!(
            verify(&attempt(next), &new, old, &mut plan).await.unwrap(),
            None
        );
        let again = SourceKey::new("demo", "again", &hash).unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
          VALUES('demo',$1,'again',$2,'text/plain','file:test','file',5)")
            .bind(again.source_id()).bind(&hash).execute(pool).await.unwrap();
        let variants = |reason: &str| {
            let mut plan = Plan::new("operator".into(), 2);
            let mut f = tempfile::NamedTempFile::new().unwrap();
            writeln!(
                f,
                "demo\tevidence\tdue\t{reason}\ndemo\tsource\t{}\tlost",
                lost.source_id()
            )
            .unwrap();
            writeln!(f, "demo\tsource\t{}\tlost", again.source_id()).unwrap();
            plan.read(f.path().to_str().unwrap(), false).unwrap();
            plan
        };
        assert_eq!(
            run_restore(&attempt(next), &new, variants("erased")).await,
            Err(DIFFERENT)
        );
        sqlx::query("UPDATE evidence_artifacts SET legal_hold=false,expires_at=now()+interval '1 day' WHERE tenant_id='demo' AND evidence_id='due'").execute(pool).await.unwrap();
        run_restore(&attempt(next), &new, variants("erased"))
            .await
            .unwrap();
        sqlx::query("UPDATE source_retention SET denied=true,hold=true WHERE tenant_id='demo' AND source_id=$1")
            .bind(lost.source_id()).execute(pool).await.unwrap();
        assert_eq!(db::losses(pool).await.unwrap(), 2);
        assert!(db::unavailable(pool, "demo", "source", &again.source_id())
            .await
            .unwrap()
            .is_some());
        control(pool, Action::Resume(next)).await.unwrap();
        new.put(&again, "text/plain", b"hello").await.unwrap();
        sqlx::query("UPDATE sources SET content_hash=$2 WHERE tenant_id='demo' AND source_id=$1")
            .bind(again.source_id())
            .bind(&hash)
            .execute(pool)
            .await
            .unwrap();
        assert!(db::unavailable(pool, "demo", "source", &again.source_id())
            .await
            .unwrap()
            .is_none());
        assert_eq!(db::losses(pool).await.unwrap(), 1);
        assert_eq!(
            db::unavailable(pool, "demo", "evidence", "due")
                .await
                .unwrap()
                .as_deref(),
            Some("erased")
        );
        assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM original_delete_retries WHERE tenant_id='demo' AND evidence_id='due')").fetch_one(pool).await.unwrap());
        // The former region has the held original. The loss record permits
        // the return and the full digest comparison resolves it.
        original.put(&lost, "text/plain", b"hello").await.unwrap();
        original.put(&again, "text/plain", b"hello").await.unwrap();
        let recover = Uuid::new_v4();
        control(pool, Action::Pause(recover)).await.unwrap();
        run_restore(&attempt(recover), &original, Plan::new(String::new(), 2))
            .await
            .unwrap();
        assert_eq!(db::losses(pool).await.unwrap(), 0);
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn abandon_refuses_an_active_move() {
        let (_db, config) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let app = AppState::new(config).await.unwrap();
        let pool = app.pg_pool().unwrap();
        let prior = Uuid::new_v4();
        sqlx::query("INSERT INTO original_moves(move_id,source_identity,target_identity) VALUES($1,'file-old','pg')")
            .bind(prior).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds,closed_at)
            VALUES($1,'file','pg','active',3600,now())").bind(prior).execute(pool).await.unwrap();
        let c = Catalog {
            id: Uuid::new_v4(),
            pass: Uuid::new_v4(),
            pool: pool.clone(),
            copy: false,
        };
        assert!(db::abandon(&c, prior, "file-old", "file")
            .await
            .unwrap_err()
            .contains("phase active"));
        assert_eq!(control(pool, Action::Status).await.unwrap().0, None);
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn abandon_retries_the_same_ids_after_partial_address_pages() {
        let (_db, mut config) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        config.source_store = SourceStoreConfig::File {
            root: dir.path().to_str().unwrap().to_owned(),
        };
        let app = AppState::new(config).await.unwrap();
        let pool = app.pg_pool().unwrap();
        let store = Arc::new(switch::open(&app.config.source_store, pool).unwrap());
        let old = store.store_identity();
        let prior = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO original_moves(move_id,source_identity,target_identity)
            VALUES($1,'pg',$2)",
        )
        .bind(prior)
        .bind(old)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds,closed_at)
            VALUES($1,'pg','file','active',3600,now())").bind(prior).execute(pool).await.unwrap();
        sqlx::query("UPDATE original_write_gate SET active_store=$1")
            .bind(old)
            .execute(pool)
            .await
            .unwrap();
        let hash = format!("{:x}", Sha256::digest(b"hello"));
        for name in ["one", "two"] {
            let key = SourceKey::new("demo", name, &hash).unwrap();
            store.put(&key, "text/plain", b"hello").await.unwrap();
            sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
                VALUES('demo',$1,$2,$3,'text/plain','file:original','file',5)")
                .bind(key.source_id()).bind(name).bind(&hash).execute(pool).await.unwrap();
        }
        let attempt = |id| Catalog {
            id,
            pass: Uuid::new_v4(),
            pool: pool.clone(),
            copy: false,
        };
        let interrupted = attempt(Uuid::new_v4());
        control(pool, Action::Pause(interrupted.id)).await.unwrap();
        db::start(&interrupted, "lost-region", "file")
            .await
            .unwrap();
        db::prepare(&interrupted, old, "lost-region", "file", None)
            .await
            .unwrap();
        let items = interrupted
            .page("source", &(String::new(), String::new()), "file")
            .await
            .unwrap();
        let page = [(&items[0], "file:lost".to_owned())];
        db::record_page(&interrupted, &page, "file", true)
            .await
            .unwrap();
        let id = Uuid::new_v4();
        let wrong = attempt(Uuid::new_v4());
        let wrong_root = tempfile::tempdir().unwrap();
        let empty = Arc::new(
            switch::open(
                &SourceStoreConfig::File {
                    root: wrong_root.path().to_str().unwrap().to_owned(),
                },
                pool,
            )
            .unwrap(),
        );
        let mut failed = Plan::new(String::new(), 2);
        failed.abandon = Some(interrupted.id);
        assert_eq!(run_restore(&wrong, &empty, failed).await, Err(DIFFERENT));
        let first = attempt(id);
        db::abandon(&first, wrong.id, old, "file").await.unwrap();
        assert!(db::record_page(&interrupted, &page, "file", true)
            .await
            .is_err());
        assert!(
            db::abandon(&attempt(Uuid::new_v4()), interrupted.id, old, "file")
                .await
                .is_err()
        );
        assert!(control(pool, Action::Resume(id)).await.is_err());
        assert!(join(&app).await.is_err());
        assert!(
            db::abandon(&wrong, interrupted.id, empty.store_identity(), "file")
                .await
                .is_err()
        );
        let key = SourceKey::new("demo", "one", &hash).unwrap();
        assert!(db::unavailable(pool, "demo", "source", &key.source_id())
            .await
            .is_err());
        assert!(db::unavailable(pool, "demo", "evidence", "example")
            .await
            .is_err());
        let guarded = munarium_store_pg::source_retention::GuardedSources::new(
            pool.clone(),
            app.source_store().clone(),
        );
        assert!(guarded.get(&key).await.is_err());
        assert!(guarded.put(&key, "text/plain", b"hello").await.is_err());
        db::prepare(&first, old, old, "file", None).await.unwrap();
        db::record_page(
            &first,
            &[(&items[0], "file:partial".to_owned())],
            "file",
            false,
        )
        .await
        .unwrap();
        // Simulate losing the client after one committed recovery page.
        for _ in 0..2 {
            let mut plan = Plan::new(String::new(), 2);
            plan.abandon = Some(wrong.id);
            run_restore(&attempt(id), &store, plan).await.unwrap();
        }
        assert_eq!(control(pool, Action::Status).await.unwrap().0, Some(id));
        assert_eq!(
            db::abandoned_targets(pool).await.unwrap(),
            vec![(interrupted.id, wrong.id, "lost-region".to_owned(), 1)]
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM sources
            WHERE tenant_id='demo' AND blob_uri IN ('file:original','file:partial','file:lost')"
            )
            .fetch_one(pool)
            .await
            .unwrap(),
            0
        );
        control(pool, Action::Resume(id)).await.unwrap();
        join(&app).await.unwrap();
        assert_eq!(guarded.get(&key).await.unwrap(), b"hello");
        sign_off(&app).await;
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn abandon_checks_unreferenced_bytes_and_authorized_deletes() {
        let (_db, mut config) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        config.source_store = SourceStoreConfig::Pg;
        let app = AppState::new(config).await.unwrap();
        let pool = app.pg_pool().unwrap();
        let store = Arc::new(switch::open(&SourceStoreConfig::Pg, pool).unwrap());
        let hash = format!("{:x}", Sha256::digest(b"extra"));
        let key = SourceKey::new("demo", "stray", &hash).unwrap();
        store.put(&key, "text/plain", b"extra").await.unwrap();
        let mut m = crate::evidence_routes::tests::manifest(0, &[]);
        m["tenant"] = "demo".into();
        let digest = format!("{:x}", Sha256::digest(b"other"));
        sqlx::query("INSERT INTO evidence_artifacts(tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,
            artifact_hash,bytes_len,media_type,kind,access_level,blob_path)
            VALUES('demo','removed','committed',$1,'removed','b',$2,5,'text/plain','table',0,'evidence/removed')")
            .bind(m).bind(format!("sha256:{digest}")).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO original_delete_retries(tenant_id,evidence_id) VALUES('demo','removed')",
        )
        .execute(pool)
        .await
        .unwrap();
        let id = Uuid::new_v4();
        let c = Catalog {
            id,
            pass: Uuid::new_v4(),
            pool: pool.clone(),
            copy: false,
        };
        let check = || async {
            let mut plan = Plan::new(String::new(), 2);
            plan.abandon = Some(id);
            compare(&c, &store, None, "pg", &mut plan).await
        };
        check().await.unwrap();
        assert_eq!(store.get(&key).await.unwrap(), b"extra");
        sqlx::query("UPDATE evidence_artifacts SET legal_hold=true WHERE tenant_id='demo' AND evidence_id='removed'").execute(pool).await.unwrap();
        assert_eq!(check().await, Err(DIFFERENT));
        sqlx::query("UPDATE evidence_artifacts SET legal_hold=false WHERE tenant_id='demo' AND evidence_id='removed'").execute(pool).await.unwrap();
        let zero_hash = format!("{:x}", Sha256::digest(b""));
        let empty = SourceKey::new("demo", "empty", &zero_hash).unwrap();
        store.put(&empty, "text/plain", b"").await.unwrap();
        let zero = SourceKey::new("demo", "denied-empty", &zero_hash).unwrap();
        store.put(&zero, "text/plain", b"").await.unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
            VALUES('demo',$1,'denied-empty',$2,'text/plain','pg:original','pg',0)")
            .bind(zero.source_id()).bind(&zero_hash).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO source_retention(tenant_id,source_id,path,denied) VALUES('demo',$1,'denied-empty',true)")
            .bind(zero.source_id()).execute(pool).await.unwrap();
        check().await.unwrap();
        for (name, denied) in [("readable", false), ("denied", true)] {
            let other = SourceKey::new("demo", name, &hash).unwrap();
            store.put(&other, "text/plain", b"extra").await.unwrap();
            sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
                VALUES('demo',$1,$2,$3,'text/plain','pg:original','pg',5)")
                .bind(other.source_id()).bind(name).bind(&hash).execute(pool).await.unwrap();
            if denied {
                sqlx::query("INSERT INTO source_retention(tenant_id,source_id,path,denied) VALUES('demo',$1,$2,true)")
                    .bind(other.source_id()).bind(name).execute(pool).await.unwrap();
            }
            assert_eq!(
                db::referenced(&c, std::slice::from_ref(&key))
                    .await
                    .unwrap(),
                vec![(key.blob_name(), denied, true)]
            );
            if denied {
                assert_eq!(check().await, Err(DIFFERENT));
            } else {
                check().await.unwrap();
                let mut held = Plan::new("operator".into(), 2);
                held.abandon = Some(id);
                let dir = tempfile::tempdir().unwrap();
                let file = dir.path().join("holds.tsv");
                std::fs::write(&file, format!("demo\tsource\t{}\n", other.source_id())).unwrap();
                held.read(file.to_str().unwrap(), true).unwrap();
                assert_eq!(
                    compare(&c, &store, None, "pg", &mut held).await,
                    Err(DIFFERENT)
                );
            }
        }
        let empty = SourceKey::new("demo", "empty", "").unwrap();

        sqlx::query(
            "INSERT INTO source_retention(tenant_id,source_id,path,denied,cleanup_state)
            VALUES('demo',$1,'empty',true,'completed')",
        )
        .bind(empty.source_id())
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(
            db::referenced(&c, std::slice::from_ref(&empty))
                .await
                .unwrap(),
            vec![(empty.blob_name(), true, false)]
        );
        assert_eq!(check().await, Err(DIFFERENT));
        assert_eq!(store.get(&key).await.unwrap(), b"extra");
    }
}
