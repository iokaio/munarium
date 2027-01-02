// SPDX-License-Identifier: Apache-2.0
//! `object-check`: after a restore, does the store still hold every object
//! that the rows of the database name? It reads only. It writes its report
//! and nothing else, and it tells an absent object from a store that does
//! not answer.
//!
//! On a serving installation an object can be purged or replaced while the
//! check looks. It therefore reads the row again before it reports a loss.
mod place;
mod report;
#[cfg(test)]
mod tests;

use crate::config::{SourceStoreConfig, StoreKind};
use munarium_core::sources::SourceKey;
use munarium_datastore::model::ArtifactManifest;
use munarium_datastore::{canonical::canonical_bytes, shard::MANIFEST};
use munarium_store_pg::object_check::{self as rows, Kind, NamedObject, RowKey};
use munarium_store_pg::PgSourceStore;
use place::{Found, Place};
use report::{Mode, Page, Position, Report, State, Verdict};
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::{sync::Semaphore, task::JoinSet};

const USAGE: &str =
    "usage: object-check --mode presence|digest --report DIRECTORY [--parallelism N]
presence compares sizes. digest also reads every object.
The same command goes on with an unfinished report.
Exit status: 0 everything is there, 1 something is lost, 2 wrong use or settings,
3 nothing lost so far, but something is left to do: the check is incomplete, some
objects were not checkable, or erased objects are there again.";

/// Looks at once for each processor. A look at the size waits for the store
/// almost all the time, a digest keeps a processor busy.
const PRESENCE_LOOKS: usize = 16;
const DIGEST_LOOKS: usize = 2;
/// Objects in a page for each look at once, so that the wait for the slowest
/// object at the end of a page stays a small part of it.
const PAGE_LOOKS: usize = 16;
/// Looks at one object whose row differs each time.
const ROW_READS: usize = 8;

struct Request {
    mode: Mode,
    report: PathBuf,
    parallelism: usize,
}

fn processors() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

impl Request {
    fn parse(args: &[String]) -> Option<Self> {
        let mut flags = crate::replica_fleet::flags(args).ok()?;
        let (mode, looks) = match flags.remove("mode")?.as_str() {
            "presence" => (Mode::Presence, PRESENCE_LOOKS),
            "digest" => (Mode::Digest, DIGEST_LOOKS),
            _ => return None,
        };
        let request = Self {
            mode,
            report: flags.remove("report").filter(|dir| !dir.is_empty())?.into(),
            parallelism: match flags.remove("parallelism") {
                Some(n) => n.parse().ok().filter(|&n| n > 0)?,
                None => processors().saturating_mul(looks),
            },
        };
        flags.is_empty().then_some(request)
    }
}

/// Why the command ends before the last row, and its exit status.
struct Stop(i32, String);

impl Stop {
    fn settings(why: impl ToString) -> Self {
        Self(2, why.to_string())
    }

    fn incomplete(why: impl Into<String>) -> Self {
        Self(3, why.into())
    }
}

pub(crate) async fn run(args: &[String]) -> i32 {
    let Some(request) = Request::parse(args) else {
        eprintln!("{USAGE}");
        return 2;
    };
    match execute(request).await {
        Ok(state) => outcome(&state),
        Err(Stop(status, why)) => {
            eprintln!("object-check: {why}");
            status
        }
    }
}

/// A loss outweighs everything else.
fn outcome(state: &State) -> i32 {
    if let Ok(json) = serde_json::to_string_pretty(state) {
        println!("{json}");
    }
    match (state.losses(), state.not_checkable() + state.not_erased()) {
        (1.., _) => 1,
        (0, 1..) => 3,
        (0, 0) => 0,
    }
}

async fn execute(request: Request) -> Result<State, Stop> {
    let url = crate::settings::direct_database_url()
        .unwrap_or_else(|| crate::settings::DATABASE_URL.text());
    if crate::settings::STORE.text() != "postgres"
        || url == crate::settings::UNSET
        || url.trim().is_empty()
    {
        return Err(Stop::settings("PostgreSQL is required"));
    }
    let config =
        crate::config::source_store_from_env(StoreKind::Postgres).map_err(Stop::settings)?;
    // One connection for the pages and the rest for originals in PostgreSQL.
    let connections = u32::try_from(processors()).unwrap_or(u32::MAX).max(2);
    let pool = rows::connect(&url, connections)
        .await
        .map_err(|_| Stop::settings("the database is not available"))?;
    let check = Check::open(&config, pool, connections, &request).await?;
    Arc::new(check).walk(request.report).await
}

struct Check {
    pool: PgPool,
    mode: Mode,
    parallelism: usize,
    originals: Place,
    /// Rows from before a move to another store can still name this one.
    database: Place,
    /// Reads from `database` at once, so that none waits too long for a
    /// connection and is taken for an unreadable object.
    database_reads: Semaphore,
    search_artifacts: Option<Place>,
}

/// One object, and where its verdict belongs in the page.
struct Look {
    row: Arc<NamedObject>,
    component: Option<Component>,
}

struct Component {
    path: String,
    bytes_len: u64,
    sha256: String,
    required: bool,
}

impl Check {
    async fn open(
        config: &SourceStoreConfig,
        pool: PgPool,
        connections: u32,
        request: &Request,
    ) -> Result<Self, Stop> {
        let any = rows::page(&pool, Kind::SearchArtifact, &RowKey::default(), 1)
            .await
            .map_err(|_| Stop::settings("the tables of this Server version are not there"))?;
        let check = Self {
            mode: request.mode,
            parallelism: request.parallelism,
            originals: Place::originals(config, &pool).map_err(Stop::settings)?,
            database: Place::Database(PgSourceStore::new(pool.clone())),
            database_reads: Semaphore::new(connections as usize - 1),
            search_artifacts: match any.is_empty() {
                true => None,
                false => Some(Place::search_artifacts(config).map_err(Stop::settings)?),
            },
            pool,
        };
        check.stores_answer().await.map_err(|why| {
            Stop::settings(format!("{why}. The check needs the right to list it"))
        })?;
        Ok(check)
    }

    async fn stores_answer(&self) -> Result<(), String> {
        let database = rows::installation(&self.pool).await;
        database.map_err(|_| "the database does not answer")?;
        for (what, place) in [
            ("originals", Some(&self.originals)),
            ("search artifacts", self.search_artifacts.as_ref()),
        ] {
            if let Some(place) = place {
                let answer = place.answers().await;
                answer.map_err(|e| format!("the store of {what} does not answer: {e}"))?;
            }
        }
        Ok(())
    }

    async fn walk(self: Arc<Self>, dir: PathBuf) -> Result<State, Stop> {
        let now = chrono::Utc::now();
        let fresh = State {
            format: 1,
            installation: rows::installation(&self.pool)
                .await
                .map_err(|_| Stop::settings("the installation has no identity"))?,
            mode: self.mode,
            originals: self.originals.location(),
            search_artifacts: self.search_artifacts.as_ref().map(Place::location),
            started_at: now,
            updated_at: now,
            finished: false,
            position: None,
            listed_bytes: 0,
            counts: Kind::ALL.map(|k| (k, Default::default())).into(),
        };
        let mut report = Report::open(&dir, fresh).map_err(Stop::settings)?;
        let result = self.kinds(&mut report).await;
        if let Err(Stop(_, why)) = result {
            let stop = Stop::incomplete(format!(
                "{why}. The report is unfinished; the same command goes on with it"
            ));
            // A loss that is already known outweighs the interruption.
            return Err(match report.state.losses() {
                0 => stop,
                n => Stop(1, format!("{n} objects are lost so far. {}", stop.1)),
            });
        }
        report.finish().map_err(Stop::incomplete)?;
        Ok(report.state)
    }

    async fn kinds(self: &Arc<Self>, report: &mut Report) -> Result<(), Stop> {
        let mut shown = Instant::now();
        for kind in Kind::ALL {
            let mut after = match &report.state.position {
                Some(at) if at.kind > kind => continue,
                Some(at) if at.kind == kind => at.row.clone(),
                _ => RowKey::default(),
            };
            // A search artifact has many components.
            let rows = match kind {
                Kind::SearchArtifact => self.parallelism,
                _ => self.parallelism.saturating_mul(PAGE_LOOKS),
            };
            let rows = i64::try_from(rows).unwrap_or(i64::MAX);
            loop {
                let found = rows::page(&self.pool, kind, &after, rows)
                    .await
                    .map_err(|_| Stop::incomplete("the database does not answer"))?;
                let Some(last) = found.last() else { break };
                after = last.key();
                let page = self.page(kind, found).await?;
                let at = Position {
                    kind,
                    row: after.clone(),
                };
                report.commit(page, at).map_err(Stop::incomplete)?;
                if shown.elapsed() >= Duration::from_secs(10) {
                    shown = Instant::now();
                    eprintln!("{}", progress(&report.state));
                }
            }
        }
        Ok(())
    }

    /// Look at every object of these rows. The lines keep the order of the
    /// rows, so the same store gives the same list.
    async fn page(self: &Arc<Self>, kind: Kind, rows: Vec<NamedObject>) -> Result<Page, Stop> {
        let mut looks = Vec::new();
        for row in rows {
            looks.extend(expand(kind, row));
        }
        let looks = Arc::new(looks);
        let mut verdicts: BTreeMap<usize, Verdict> = BTreeMap::new();
        let mut tasks = JoinSet::new();
        for at in 0..looks.len() {
            if tasks.len() >= self.parallelism {
                collect(&mut tasks, &mut verdicts).await?;
            }
            let (check, looks) = (self.clone(), looks.clone());
            tasks.spawn(async move { (at, check.judge(kind, &looks[at]).await) });
        }
        while !tasks.is_empty() {
            collect(&mut tasks, &mut verdicts).await?;
        }
        if verdicts.values().any(|v| *v == UNREADABLE) {
            // One bad object is a line in the list. A store that is away is
            // none: the page does not count and is read again later.
            self.stores_answer().await.map_err(Stop::incomplete)?;
        }
        self.excuse_live(kind, &looks, &mut verdicts).await?;
        let mut page = Page::new();
        for (at, verdict) in &verdicts {
            let Look { row, component } = &looks[*at];
            let component = component.as_ref().map(|c| c.path.as_str());
            page.add(kind, &row.key(), component, verdict)
                .map_err(Stop::incomplete)?;
        }
        Ok(page)
    }

    /// An erased row can share the name of its object with a live one. Then
    /// the bytes belong to the live row and must stay.
    async fn excuse_live(
        &self,
        kind: Kind,
        looks: &[Look],
        verdicts: &mut BTreeMap<usize, Verdict>,
    ) -> Result<(), Stop> {
        let back = verdicts.iter_mut().filter(|(_, v)| is_back(v));
        let back: Vec<_> = back.map(|(at, v)| (&looks[*at].row, v)).collect();
        if back.is_empty() {
            return Ok(());
        }
        let names = back.iter().map(|(r, _)| (r.tenant.clone(), r.path.clone()));
        let (tenants, paths): (Vec<_>, Vec<_>) = names.unzip();
        let live = rows::still_named(&self.pool, kind, &tenants, &paths)
            .await
            .map_err(|_| Stop::incomplete("the database does not answer"))?;
        for ((row, verdict), name) in back.into_iter().zip(tenants.into_iter().zip(paths)) {
            if live.contains(&name) {
                *verdict = Verdict::NotRequired(row.released.clone().unwrap_or_default());
            }
        }
        Ok(())
    }

    async fn judge(&self, kind: Kind, look: &Look) -> Result<Verdict, Stop> {
        let away = |_| Stop::incomplete("the database does not answer");
        let mut row = look.row.clone();
        let mut second = false;
        for _ in 0..ROW_READS {
            let verdict = self.look(kind, &row, look.component.as_ref()).await;
            if verdict == UNREADABLE && !second {
                second = true;
                continue;
            }
            if !verdict.is_loss() && !is_back(&verdict) {
                return Ok(verdict);
            }
            let now = rows::again(&self.pool, kind, &row.key()).await;
            let Some(mut now) = now.map_err(away)? else {
                return Ok(Verdict::NotRequired("removed".into()));
            };
            // Sealed once. `expand` has taken it from the row.
            now.manifest = None;
            if now == *row {
                return Ok(verdict);
            }
            row = Arc::new(now);
        }
        Ok(Verdict::NotCheckable("row-keeps-changing"))
    }

    async fn look(&self, kind: Kind, row: &NamedObject, component: Option<&Component>) -> Verdict {
        let erased = row.released.as_deref() == Some(rows::ERASED);
        // Bytes that must not be there need no comparison.
        let digest = self.mode == Mode::Digest && !erased;
        let (want, sha256, found) = match (kind, component, &self.search_artifacts) {
            (Kind::SearchArtifact, Some(c), Some(place)) => {
                let found = place.component(&row.path, &c.path, c.bytes_len, digest);
                (c.bytes_len, &c.sha256, found.await)
            }
            // Nobody knows its components. An artifact without a manifest is
            // lost all the same.
            (Kind::SearchArtifact, None, Some(place)) => {
                match place.component(&row.path, MANIFEST, 0, false).await {
                    Ok(Found::Bytes { .. }) => return Verdict::NotCheckable("manifest"),
                    nothing => (0, &row.sha256, nothing),
                }
            }
            // The first artifact was cataloged after the check had started.
            (Kind::SearchArtifact, _, None) => return Verdict::NotCheckable("store-not-open"),
            _ => {
                let place = match row.backend.as_deref() {
                    Some("pg") => &self.database,
                    Some(other) if other != self.originals.backend() => {
                        return Verdict::NotCheckable("other-store")
                    }
                    _ => &self.originals,
                };
                let Ok(want) = u64::try_from(row.bytes_len) else {
                    return Verdict::NotCheckable("row");
                };
                let Ok(key) = SourceKey::new(&row.tenant, &row.path, &row.sha256) else {
                    return Verdict::NotCheckable("row");
                };
                let _turn = match place {
                    Place::Database(_) => self.database_reads.acquire().await.ok(),
                    _ => None,
                };
                let found = place.original(&key, want, digest).await;
                (want, &row.sha256, found)
            }
        };
        let verdict = match found {
            Err(_) => return UNREADABLE,
            Ok(Found::Bytes { len, .. }) if erased => return Verdict::NotErased(len),
            Ok(Found::Nothing) => Verdict::Missing,
            Ok(Found::Bytes { len, .. }) if len != want => Verdict::WrongSize { want, found: len },
            Ok(Found::Bytes {
                sha256: Some(found),
                ..
            }) if found != *sha256 => Verdict::WrongDigest {
                want: sha256.clone(),
                found,
            },
            Ok(Found::Bytes { len, .. }) => Verdict::Present(len),
        };
        if !verdict.is_loss() {
            return verdict;
        }
        // Until its grant is spent, an upload can be absent or be replaced.
        if row.awaited && row.released.is_none() {
            return Verdict::NeverArrived;
        }
        // A reason to be absent does not explain other bytes.
        if verdict == Verdict::Missing {
            if let Some(why) = &row.released {
                return Verdict::NotRequired(why.clone());
            }
            if component.is_some_and(|c| !c.required) {
                return Verdict::NotRequired("optional".into());
            }
        }
        verdict
    }
}

const UNREADABLE: Verdict = Verdict::NotCheckable("read-failed");

fn is_back(verdict: &Verdict) -> bool {
    matches!(verdict, Verdict::NotErased(_))
}

async fn collect(
    tasks: &mut JoinSet<(usize, Result<Verdict, Stop>)>,
    verdicts: &mut BTreeMap<usize, Verdict>,
) -> Result<(), Stop> {
    if let Some(done) = tasks.join_next().await {
        let (at, verdict) = done.map_err(|_| Stop::incomplete("a read was interrupted"))?;
        verdicts.insert(at, verdict?);
    }
    Ok(())
}

/// A search artifact is its manifest and every component that it names. The
/// column counts only if its bytes have the digest that is the artifact's ID.
/// Otherwise the artifact stays one object whose components are not known.
fn expand(kind: Kind, mut row: NamedObject) -> Vec<Look> {
    let manifest = row.manifest.take();
    let row = Arc::new(row);
    let one = |component| Look {
        row: row.clone(),
        component,
    };
    if kind != Kind::SearchArtifact {
        return vec![one(None)];
    }
    let known = manifest
        .and_then(|m| serde_json::from_value::<ArtifactManifest>(m).ok())
        .and_then(|m| Some((canonical_bytes(&m).ok()?, m)))
        .filter(|(bytes, _)| format!("{:x}", Sha256::digest(bytes)) == row.part);
    let Some((bytes, manifest)) = known else {
        return vec![one(None)];
    };
    let mut looks: Vec<_> = manifest
        .components
        .iter()
        .map(|c| {
            one(Some(Component {
                path: c.path.clone(),
                bytes_len: c.bytes_len,
                sha256: c.sha256.clone(),
                required: c.required,
            }))
        })
        .collect();
    looks.push(one(Some(Component {
        path: MANIFEST.into(),
        bytes_len: bytes.len() as u64,
        sha256: row.part.clone(),
        required: true,
    })));
    looks
}

fn progress(state: &State) -> String {
    let mut text = String::from("object-check:");
    for (kind, c) in &state.counts {
        let free: u64 = c.not_required.values().sum();
        let unknown: u64 = c.not_checkable.values().sum();
        text += &format!(
            " {} present={} lost={} not_required={free} never_arrived={} not_erased={} \
             not_checkable={unknown};",
            kind.as_str(),
            c.present,
            c.losses(),
            c.never_arrived,
            c.not_erased
        );
    }
    text
}
