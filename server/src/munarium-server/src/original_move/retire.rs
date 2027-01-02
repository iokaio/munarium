// SPDX-License-Identifier: Apache-2.0
//! Retirement is always explicit. External deletion belongs to the deployer.
use super::*;
use munarium_store_pg::original_retirement::{Entry, Proof, Retirement};
use std::{io::BufRead, path::Path};

const HELP:&str="originals retire --move UUID --location source|target --declared-by NAME (--all yes|--list FILE) [--target-root PATH] [--confirm yes] [--declare-unreachable yes|--declare-lost yes] [--versions-and-parts-removed yes]";

// Normal object listings omit the staging files of local PUTs.
fn empty_root(root: &Path) -> Result<bool> {
    const ISSUE: &str = "cannot check file store";
    let mut directories = vec![root.to_path_buf()];
    while let Some(path) = directories.pop() {
        let inaccessible = |error: std::io::Error| {
            eprintln!("cannot inspect {path:?} ({error}). Give the verification account read and traversal access to that directory and repeat retirement.");
            ISSUE
        };
        for item in std::fs::read_dir(&path).map_err(inaccessible)? {
            let item = item.map_err(inaccessible)?;
            if !item.file_type().map_err(inaccessible)?.is_dir() {
                return Ok(false);
            }
            directories.push(item.path())
        }
    }
    Ok(true)
}

struct Operator {
    db: Retirement,
    pool: PgPool,
    store: Option<ObjectSourceStore>,
    active: Option<ObjectSourceStore>,
    active_root: Option<String>,
    root: Option<String>,
    versions: bool,
    lost: bool,
    confirm: bool,
    declare: bool,
}

impl Operator {
    async fn absent(
        &self,
        entry: &Entry,
        store: Option<&ObjectSourceStore>,
        root: Option<&str>,
    ) -> Result<Proof> {
        let key = SourceKey::new(&entry.tenant_id, &entry.path, &entry.sha256)
            .map_err(|_| "invalid object path")?;
        if let Some(store) = store {
            match tokio::time::timeout(Duration::from_secs(10), store.exists(&key)).await {
                Ok(Ok(true)) => return Err("object still present"),
                Ok(Ok(false)) => {
                    if let Some(root) = root {
                        return match ObjectSourceStore::retired_file_absent(root, &key) {
                            Ok(true) => Ok(Proof::Absent),
                            Ok(false) => Err("object or staged upload still present"),
                            Err(_) => Err("cannot verify absence of staged files"),
                        };
                    }
                    if self.versions {
                        return Ok(Proof::VersionsDeclared);
                    }
                    return Err("current object absent, older versions not checked. Declare removal of versions and upload parts first");
                }
                _ => {}
            }
        }
        if self.lost {
            Ok(Proof::Lost)
        } else if self.declare {
            Ok(Proof::Declared)
        } else {
            Err("cannot verify absence")
        }
    }

    async fn one(&self, e: &Entry) -> Result<Proof> {
        let proof = if !self.confirm {
            Proof::Inspect
        } else if self.db.inactive == "pg" {
            Proof::Postgres
        } else {
            self.absent(e, self.store.as_ref(), self.root.as_deref())
                .await?
        };
        let active = if !self.db.whole && e.kind == "source" && self.active.is_some() {
            Some(
                self.absent(e, self.active.as_ref(), self.active_root.as_deref())
                    .await,
            )
        } else {
            None
        };
        let checked = active.and_then(Result::ok);
        if let Err(reason) = self.db.close(&self.pool, e, proof, checked).await {
            if let (munarium_store_pg::original_retirement::ACTIVE_COPY, Some(Err(detail))) =
                (reason, active)
            {
                eprintln!(
                    "{}",
                    serde_json::json!({"tenant_id":e.tenant_id,"object_id":e.object_id,"active_check":detail})
                );
            }
            return Err(reason);
        }
        Ok(proof)
    }

    async fn batch(&self, items: &[Entry]) -> u64 {
        let mut refused = 0;
        for entry in items {
            let result = self.one(entry).await;
            if result.is_err() {
                refused += 1
            }
            println!(
                "{}",
                serde_json::json!({
                    "tenant_id":entry.tenant_id,"kind":entry.kind,"object_id":entry.object_id,
                    "declared_by":self.db.actor,"time":chrono::Utc::now().to_rfc3339(),
                    "outcome":match result{Ok(p)=>p.description(),Err(e)=>e},
                    "refused":result.is_err(),
                })
            );
        }
        refused
    }

    async fn list(&self, file: std::fs::File) -> Result<u64> {
        let mut batch = Vec::new();
        let mut refused = 0;
        let lines = std::io::BufReader::new(file).lines();
        for (index, row) in lines.enumerate() {
            let line = row.map_err(|_| "cannot read list")?;
            let fields: Vec<_> = line.split('\t').collect();
            let [t, kind, id] = fields.as_slice() else {
                eprintln!(
                    "line {} requires a tenant, kind and object ID separated by tabs",
                    index + 1
                );
                refused += 1;
                continue;
            };
            match self.db.find(&self.pool, t, kind, id).await {
                Ok(e) => batch.push(e),
                Err(reason) => {
                    println!(
                        "{}",
                        serde_json::json!({"tenant_id":t,"kind":kind,"object_id":id,"refused":true,"outcome":reason})
                    );
                    refused += 1;
                }
            }
            if batch.len() == 128 {
                refused += self.batch(&batch).await;
                batch.clear();
            }
        }
        Ok(refused + self.batch(&batch).await)
    }

    async fn whole(&self) -> Result<u64> {
        let mut after = (String::new(), String::new(), String::new());
        let mut refused = 0;
        loop {
            let page = self
                .db
                .page(&self.pool, (&after.0, &after.1, &after.2))
                .await?;
            let Some(last) = page.last() else { break };
            after = (
                last.tenant_id.clone(),
                last.kind.clone(),
                last.object_id.clone(),
            );
            refused += self.batch(&page).await;
        }
        if self.confirm && self.db.inactive != "pg" {
            if let Some(path) = &self.root {
                if Path::new(path).is_dir() && !empty_root(Path::new(path))? {
                    return Err("file store still contains objects or staged uploads");
                }
            }
            if let Some(store) = &self.store {
                match tokio::time::timeout(Duration::from_secs(30), store.retired_store_empty())
                    .await
                {
                    Ok(Ok(false)) => return Err("store still contains objects"),
                    Ok(Ok(true)) => {}
                    _ if self.declare || self.lost => {}
                    _ => return Err("cannot verify store is empty"),
                }
            } else if !self.declare && !self.lost {
                return Err("inactive store unavailable");
            }
        }
        if self.confirm && self.db.inactive == "pg" && self.db.pg_rows_remain(&self.pool).await? {
            return Err("PostgreSQL still contains originals, reconcile the remaining obligations and untracked paths");
        }
        Ok(refused)
    }
}

pub(super) async fn execute(args: &[String]) -> Result<()> {
    use crate::config::{SourceStoreConfig as Config, StoreKind};
    let mut f = crate::replica_fleet::flags(args).map_err(|_| HELP)?;
    let id = f
        .remove("move")
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|id| !id.is_nil())
        .ok_or(HELP)?;
    let actor = f
        .remove("declared-by")
        .filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or(HELP)?;
    let location = f
        .remove("location")
        .filter(|s| matches!(s.as_str(), "source" | "target"))
        .ok_or(HELP)?;
    let list = f.remove("list");
    let root = f.remove("target-root");
    let mut yes = |key: &str| match f.remove(key).as_deref() {
        Some("yes") => Ok(true),
        None => Ok(false),
        _ => Err(HELP),
    };
    let confirm = yes("confirm")?;
    let declare = yes("declare-unreachable")?;
    let versions = yes("versions-and-parts-removed")?;
    let lost = yes("declare-lost")?;
    let whole = yes("all")?;
    if !f.is_empty()
        || whole == list.is_some()
        || (declare || versions || lost) && !confirm
        || declare && lost
    {
        return Err(HELP);
    }
    let pool = connect(2).await?;
    let cfg = crate::config::source_store_from_env(StoreKind::Postgres)
        .map_err(|_| "check active source store settings")?;
    let expected = switch::identity(&cfg);
    if let Config::File { root } = &cfg {
        crate::replica_fleet::mount::require(
            &pool,
            Path::new(root),
            munarium_store_pg::fleet::UNCONFIRMED_SECS,
        )
        .await?;
    }
    let (inactive, store) = match (crate::settings::MOVE_STORE.text().as_str(), root.clone()) {
        ("pg", None) => ("pg".to_owned(), None),
        ("file", Some(root)) if !root.is_empty() => {
            let path = Path::new(&root);
            let canonical = std::fs::canonicalize(path)
                .ok()
                .or_else(|| {
                    Some(
                        std::fs::canonicalize(path.parent()?)
                            .ok()?
                            .join(path.file_name()?),
                    )
                })
                .unwrap_or_else(|| path.to_owned());
            let identity = switch::identity(&Config::File {
                root: canonical.to_str().ok_or("invalid file root")?.to_owned(),
            });
            let store = if path.is_dir() {
                Some(ObjectSourceStore::local(&root).map_err(|_| "cannot open inactive store")?)
            } else {
                None
            };
            (identity, store)
        }
        ("az" | "s3" | "gcs", None) => {
            let (store, id) = config::target()?;
            (id, Some(store))
        }
        _ => {
            return Err(
                "set MUNARIUM_MOVE_STORE for the inactive store, and --target-root only for file",
            )
        }
    };
    let minimum_seconds = if whole {
        crate::recovery_window::seconds()
            .map_err(|_| "invalid MUNARIUM_RECOVERY_WINDOW_DAYS")?
            .ok_or("whole-store retirement requires MUNARIUM_RECOVERY_WINDOW_DAYS")?
    } else {
        0.0
    };
    let db = Retirement {
        id,
        location,
        inactive,
        actor,
        whole,
        expected_active: expected.clone(),
        minimum_seconds,
    };
    if db.validate(&pool).await? != expected {
        return Err("configure the active source store for this catalog");
    }
    let active_root = if let Config::File { root } = &cfg {
        Some(root.clone())
    } else {
        None
    };
    let active = if matches!(cfg, Config::Pg) {
        None
    } else {
        Some(crate::state::build_object_store(&cfg).map_err(|_| "cannot check active store")?)
    };
    let op = Operator {
        db,
        pool,
        store,
        confirm,
        declare,
        versions,
        lost,
        root,
        active,
        active_root,
    };
    if declare {
        eprintln!("An unreachable store is declared by the operator, not verified")
    }
    let refused = match list {
        Some(path) => {
            op.list(std::fs::File::open(path).map_err(|_| "cannot open list")?)
                .await?
        }
        None => op.whole().await?,
    };
    if refused != 0 {
        return Err("retirement incomplete, see refusals");
    }
    Ok(())
}
