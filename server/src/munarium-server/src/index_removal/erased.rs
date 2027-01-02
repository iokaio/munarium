// SPDX-License-Identifier: Apache-2.0
//! `erased-index-files`: which index files can still have passages of a
//! document whose erasure was ordered, and what each one waits for.
use munarium_core::Result;
use munarium_retrieval::RetrievalMode;
use munarium_store_pg::index_removals::{self, ErasedFile, Stays};
use serde::Serialize;
use sqlx::PgPool;

const USAGE: &str = "usage: erased-index-files
Writes one line of JSON for each index artifact that can still have passages of a
document whose erasure was ordered. Exit status: 0 there is none, 2 wrong use or
settings, 3 there are some.";

#[derive(Serialize)]
struct Line {
    #[serde(flatten)]
    file: ErasedFile,
    /// What ends the wait.
    waits_for: String,
}

pub(crate) async fn run(args: &[String]) -> i32 {
    if !args.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    let url = crate::settings::direct_database_url()
        .unwrap_or_else(|| crate::settings::DATABASE_URL.text());
    let window = match window() {
        Ok(window) => window,
        Err(why) => {
            eprintln!("erased-index-files: {why}");
            return 2;
        }
    };
    let Ok(pool) = munarium_store_pg::object_check::connect(&url, 2).await else {
        eprintln!("erased-index-files: the database is not available");
        return 2;
    };
    let mut found = false;
    let report = walk(&pool, window, |line| {
        found = true;
        println!("{line}");
    });
    match report.await {
        Ok(()) if found => 3,
        Ok(()) => 0,
        Err(error) => {
            eprintln!("erased-index-files: {error}");
            2
        }
    }
}

/// The recovery window in seconds, or why no index file is removed.
type Window = std::result::Result<f64, &'static str>;

fn window() -> std::result::Result<Window, String> {
    let idle = crate::settings::values::SESSION_IDLE_TTL_SECS.read()?;
    let retention = crate::settings::DATASTORE_RETIRED_RETENTION.text();
    let (mode, _) = RetrievalMode::parse(&crate::settings::RETRIEVAL_MODE.text());
    let pinned = super::pinned_for_ever(idle, &retention);
    Ok(window_in(mode, crate::recovery_window::seconds()?, pinned))
}

/// `pinned`: sessions never expire and no retention says how long they count.
fn window_in(mode: RetrievalMode, seconds: Option<f64>, pinned: bool) -> Window {
    match seconds {
        _ if mode == RetrievalMode::Postgres => Err(
            "a MUNARIUM_RETRIEVAL_MODE of mirror, shadow or datastore; in mode postgres nothing \
             removes index files",
        ),
        None => Err("MUNARIUM_RECOVERY_WINDOW_DAYS, which is not set, so these files stay"),
        Some(_) if pinned => {
            Err("MUNARIUM_DATASTORE_RETIRED_RETENTION, which is not set, so these files stay")
        }
        Some(seconds) => Ok(seconds),
    }
}

async fn walk(pool: &PgPool, window: Window, mut write: impl FnMut(String)) -> Result<()> {
    let mut after = (String::new(), String::new());
    loop {
        let (tenant, version) = (&after.0, &after.1);
        let page = index_removals::versions_with_files_after(pool, (tenant, version), super::PAGE);
        let page = page.await?;
        for (tenant, version) in &page {
            for file in index_removals::erased_files(pool, tenant, version).await? {
                let waits_for = waits_for(&file, window);
                let line = serde_json::to_string(&Line { file, waits_for });
                write(line.map_err(|e| munarium_core::KernelError::Storage(e.to_string()))?);
            }
        }
        match page.into_iter().next_back() {
            Some(last) => after = last,
            None => return Ok(()),
        }
    }
}

fn waits_for(file: &ErasedFile, window: Window) -> String {
    match (file.stays, file.given_up_at, window) {
        (Stays::Hold, ..) => "the end of the hold on the document".into(),
        (Stays::Active, ..) => "a new index version without the document".into(),
        (_, _, Err(why)) => why.into(),
        (Stays::GivenUp, Some(at), Ok(window)) => {
            let end = at + chrono::Duration::seconds(window as i64);
            format!(
                "the end of the recovery window on {}",
                end.format("%Y-%m-%d")
            )
        }
        _ => {
            "the end of MUNARIUM_DATASTORE_RETIRED_RETENTION and then of the recovery window".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_says_what_ends_it() {
        let file = |stays, given_up_at: Option<&str>| ErasedFile {
            tenant_id: "t".into(),
            index_version_id: "v".into(),
            artifact_id: "a".into(),
            bytes: 1,
            stays,
            documents: None,
            given_up_at: given_up_at.map(|at| at.parse().unwrap()),
        };
        let given_up = file(Stays::GivenUp, Some("2027-01-01T12:00:00Z"));
        let week = Ok(7.0 * 86_400.0);
        let unset = window_in(RetrievalMode::Datastore, None, false);
        let unread = window_in(RetrievalMode::Postgres, Some(86_400.0), false);
        let pinned = window_in(RetrievalMode::Mirror, Some(86_400.0), true);
        assert_eq!(window_in(RetrievalMode::Shadow, Some(2.0), false), Ok(2.0));
        for (file, window, expected) in [
            (file(Stays::Hold, None), unset, "end of the hold"),
            (file(Stays::Active, None), week, "new index version"),
            (file(Stays::Old, None), week, "RETIRED_RETENTION"),
            (
                file(Stays::Old, None),
                unset,
                "WINDOW_DAYS, which is not set",
            ),
            (
                file(Stays::Old, None),
                pinned,
                "RETENTION, which is not set",
            ),
            (given_up.clone(), week, "2027-01-08"),
            (given_up, unread, "in mode postgres nothing removes"),
        ] {
            let text = waits_for(&file, window);
            assert!(text.contains(expected), "{text}");
        }
    }
}
