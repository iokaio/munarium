// SPDX-License-Identifier: Apache-2.0
//! The large setting: who has to turn it on, and which limits a table gets.
use super::*;
use munarium_compute_wire::{large_limits, LARGE, STANDARD};
use std::time::{Duration, Instant};

const ROWS: usize = 100_001;

fn rows_csv(rows: usize) -> String {
    let mut csv = String::from("\"dome\",\"state\"\n");
    for n in 0..rows {
        csv += if n % 2 == 0 { "west,x\n" } else { "east,x\n" };
    }
    csv
}
/// `done` answers for a table of this many rows.
fn worker_for(large: bool, rows: usize) -> FakeWorker {
    let mut fake = worker();
    fake.done.as_mut().unwrap().rows_read = rows as u64;
    if large {
        fake.description
            .profiles
            .push(large_limits(1_000_000_000, 256));
    }
    fake
}
fn allow_large(s: &mut McpSettings) {
    s.compute = s.compute.take().map(Connection::with_large);
}
async fn seal(f: &Example, rows: usize) -> (String, String) {
    let csv = rows_csv(rows);
    let id = seal_csv(&f.app, &f.token, &csv, ["dome", "state"], rows as i64).await;
    (id, csv)
}
fn detail(r: &Value) -> &str {
    r["structuredContent"]["detail"].as_str().unwrap()
}

#[tokio::test]
async fn a_table_above_the_standard_limits_needs_both_settings() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    // Without Server's setting the worker's makes no difference.
    let fake = worker_for(true, ROWS);
    let f = example(&url, &fake, |_| {}).await;
    let (id, csv) = seal(&f, ROWS).await;
    let r = f.run_on(&id, &csv).await;
    assert_eq!(problem_slug(&r), "evidence-not-computable");
    assert_eq!(r["structuredContent"]["limit"], "rows");
    assert!(detail(&r).contains("within the standard profile limits"));
    let describe = json!({"mode":"describe","evidence_id":id});
    let d = f.call(Revision::Modern, describe.clone()).await;
    assert_eq!(d["structuredContent"]["computable"], false);
    assert_eq!(d["structuredContent"]["limits"]["rows"], 100_000);
    assert!(fake.opened().is_empty());

    // Without the worker's setting nothing is sent, and standard tables run.
    let fake = worker_for(false, ROWS);
    let f = example(&url, &fake, allow_large).await;
    let r = f.run_on(&id, &csv).await;
    assert_eq!(problem_slug(&r), "compute-unavailable");
    assert!(detail(&r).contains("COMPUTE_LARGE=enabled"), "{r}");
    assert!(fake.opened().is_empty());
    let fake = worker_for(false, 4);
    let f = example(&url, &fake, allow_large).await;
    assert_eq!(f.run().await["structuredContent"]["derived"], true);
    assert_eq!(fake.opened()[0].0, STANDARD);

    // With both, the table runs under the large limits and has their time.
    let fake = worker_for(true, ROWS);
    let f = example(&url, &fake, allow_large).await;
    let d = f.call(Revision::Modern, describe).await;
    assert_eq!(d["structuredContent"]["computable"], true);
    assert_eq!(d["structuredContent"]["limits"]["rows"], 1_000_000);
    assert_eq!(d["structuredContent"]["limits"]["table_bytes"], 268435456);
    let schema = crate::mcp_compute::output_schema(&f.app.mcp.settings);
    assert!(schema.to_string().contains(r#""maximum":1000000"#));
    let r = f.run_on(&id, &csv).await;
    assert_eq!(r["structuredContent"]["rows"], ROWS, "{r}");
    let (profile, millis) = fake.opened().remove(0);
    assert_eq!(profile, LARGE);
    assert!((40_000..=45_000).contains(&millis), "{millis}");
    assert_eq!(fake.table_bytes(), csv.len() as u64);

    // A table inside the standard limits keeps them, with their time.
    let fake = worker_for(true, 4);
    let f = example(&url, &fake, allow_large).await;
    assert_eq!(f.run().await["structuredContent"]["derived"], true);
    let (profile, millis) = fake.opened().remove(0);
    assert_eq!(profile, STANDARD);
    assert!(millis <= 15_000, "{millis}");
}

#[tokio::test]
async fn a_worker_with_other_large_limits_is_not_compatible() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    for case in ["rows", "name", "fuel", "third"] {
        let mut fake = worker_for(true, 4);
        let profiles = &mut fake.description.profiles;
        match case {
            "rows" => profiles[1].rows += 1,
            "name" => profiles[1].profile = "huge".into(),
            "fuel" => profiles[1].fuel_per_byte += 1,
            _ => profiles.push(large_limits(1_000_000_000, 256)),
        }
        let f = example(&url, &fake, allow_large).await;
        assert_eq!(problem_slug(&f.run().await), "compute-unavailable");
        assert!(fake.opened().is_empty(), "{case}");
        f.pool().close().await;
    }
}

/// Longer than any standard request may take. The next caller is refused
/// while the large run has the worker, and the operator's limit still wins.
#[tokio::test]
async fn a_large_run_has_its_own_time_and_the_worker_for_itself() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker_for(true, ROWS);
    fake.delay = Duration::from_millis(15_500);
    let f = example(&url, &fake, allow_large).await;
    let g = example(&url, &fake, allow_large).await;
    let (id, csv) = seal(&f, ROWS).await;
    let start = Instant::now();
    let other = async {
        while fake.table_bytes() < csv.len() as u64 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(problem_slug(&g.run_on(&id, &csv).await), "overloaded");
        assert_eq!(problem_slug(&g.run().await), "overloaded");
        let again = f.run().await;
        assert_eq!(problem_slug(&again), "overloaded");
        assert!(detail(&again).contains("token run limit reached"));
    };
    let (r, _) = tokio::join!(f.run_on(&id, &csv), other);
    assert_eq!(r["structuredContent"]["derived"], true, "{r}");
    assert!(start.elapsed() > Duration::from_secs(15));
    let h = example(&url, &fake, |s| {
        allow_large(s);
        s.call_deadline_secs = 2;
    })
    .await;
    let start = Instant::now();
    assert_eq!(problem_slug(&h.run_on(&id, &csv).await), "compute-timeout");
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_large_run_is_withheld_after_revocation_and_ends_with_its_caller() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker_for(true, ROWS);
    let pause = fake.pause_after_upload();
    let f = example(&url, &fake, allow_large).await;
    let g = example(&url, &fake, allow_large).await;
    let (id, csv) = seal(&f, ROWS).await;
    let revoke = async {
        pause.wait().await;
        f.revoke().await;
        pause.resume();
    };
    let (r, _) = tokio::join!(f.run_on(&id, &csv), revoke);
    assert_eq!(problem_slug(&r), "token-revoked");
    assert!(r["structuredContent"].get("result").is_none());
    tokio::select! {
        _=pause.wait()=>(),
        _=g.run_on(&id, &csv)=>panic!("expected the worker to wait"),
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while fake.cancelled() == 0 || fake.available_slots() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the worker's stream ends with its caller");
}
