// SPDX-License-Identifier: Apache-2.0
//! Test only scripted wire responses. The engine suite covers JavaScript.
use super::*;
use munarium_compute_wire::{
    fake::Disconnect,
    v2::{Failure, FailureKind},
};

#[tokio::test]
async fn no_read_before_admission_and_distinct_hash_failures() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut busy = worker();
    busy.refusal = Some(Failure::new(
        FailureKind::Overloaded,
        "busy",
        "never forwarded",
    ));
    let f = example(&url, &busy, |_| {}).await;
    // Fill the staging share. A premature read would find the corrupt object.
    let disk = &f.app.download_disk;
    let held = disk.reserve_compute(disk.build_limit()).unwrap();
    sqlx::query("UPDATE source_blobs SET bytes='invalid' WHERE tenant_id=$1")
        .bind(TENANT)
        .execute(f.pool())
        .await
        .unwrap();
    assert_eq!(problem_slug(&f.run().await), "overloaded");
    drop(held);
    let mut args = f.arguments();
    args["artifact_hash"] = json!(format!("sha256:{}", "ab".repeat(32)));
    let p = f.call(Revision::Modern, args).await;
    assert_eq!(problem_slug(&p), "evidence-hash-mismatch");
    assert!(p["structuredContent"]["detail"]
        .as_str()
        .unwrap()
        .contains("supplied"));
    assert_eq!(busy.table_bytes(), 0);
    let fake = worker();
    let g = example(&url, &fake, |_| {}).await;
    let p = g.run().await;
    assert_eq!(problem_slug(&p), "evidence-hash-mismatch");
    assert!(p["structuredContent"]["detail"]
        .as_str()
        .unwrap()
        .contains("stored"));
    assert_eq!(fake.table_bytes(), 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM mcp_compute_completions WHERE result_sha256 IS NULL"
        )
        .fetch_one(g.pool())
        .await
        .unwrap(),
        3
    );
    sqlx::query("UPDATE source_blobs SET bytes=$1 WHERE tenant_id=$2")
        .bind(CSV_BYTES.as_bytes())
        .bind(TENANT)
        .execute(g.pool())
        .await
        .unwrap();
    assert_eq!(g.run().await["structuredContent"]["derived"], true);
}

#[tokio::test]
async fn incompatible_disconnected_and_invalid_worker_replies() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    for (case, slug) in [
        ("version", "compute-unavailable"),
        ("missing", "compute-unavailable"),
        ("disconnected", "compute-unavailable"),
        ("digest", "compute-unavailable"),
        ("canonical", "compute-unavailable"),
        ("size", "program-limit"),
        ("row_count", "evidence-incomplete"),
        ("hash", "evidence-hash-mismatch"),
        ("transfer", "compute-unavailable"),
        ("engine", "compute-unavailable"),
    ] {
        let mut fake = worker();
        let d = fake.done.as_mut().unwrap();
        match case {
            "version" => fake.description.protocol_version += 1,
            "missing" => fake.disconnect = Some(Disconnect::Admitted),
            "disconnected" => fake.disconnect = Some(Disconnect::Uploaded),
            "digest" => d.worker_sha256[0] ^= 1,
            "canonical" => d.outcome = Some(Outcome::CanonicalJson(b"[1, 2]".to_vec())),
            "size" => d.outcome = Some(Outcome::CanonicalJson(vec![b' '; 32769])),
            "row_count" => d.rows_read = 3,
            "hash" => {
                d.outcome = Some(Outcome::Failure(Failure::new(
                    FailureKind::EvidenceHashMismatch,
                    "stored_bytes",
                    "private",
                )))
            }
            "transfer" => {
                d.outcome = Some(Outcome::Failure(Failure::new(
                    FailureKind::ComputeUnavailable,
                    "program_hash_mismatch",
                    "private",
                )))
            }
            "engine" => {
                d.outcome = Some(Outcome::Failure(Failure::new(
                    FailureKind::ComputeUnavailable,
                    "engine_fault",
                    "private",
                )))
            }
            _ => unreachable!(),
        }
        let f = example(&url, &fake, |_| {}).await;
        let r = f.run().await;
        assert_eq!(problem_slug(&r), slug, "{case}");
        assert!(r["structuredContent"].get("result").is_none());
        assert!(!r.to_string().contains("private"));
        if case == "version" {
            assert_eq!(fake.table_bytes(), 0)
        }
        f.pool().close().await;
    }
}

#[tokio::test]
async fn largest_quoted_reply_and_unusual_literal_keys_on_both_revisions() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    for value in [
        json!("\"".repeat(16383)),
        json!({"$serde_json::private::Number":"literal","__proto__":null}),
    ] {
        let mut fake = worker();
        let bytes =
            munarium_compute_wire::canonicalize(&serde_json::to_vec(&value).unwrap()).unwrap();
        if value.is_string() {
            assert_eq!(bytes.len(), 32768)
        }
        // Check the structured result on the wire independently of the reply decoder.
        let mut fragment = br#""result":"#.to_vec();
        fragment.extend_from_slice(&bytes);
        fake.done.as_mut().unwrap().outcome = Some(Outcome::CanonicalJson(bytes));
        let f = example(&url, &fake, |s| s.result_max_bytes = 106496).await;
        for revision in [Revision::Legacy, Revision::Modern] {
            let reply = f
                .response(
                    revision,
                    "tools/call",
                    json!({"name":"compute_evidence","arguments":f.arguments()}),
                )
                .await;
            assert!(reply.bytes.windows(fragment.len()).any(|w| w == fragment));
            let r = &reply.body["result"];
            assert_eq!(r["isError"], false);
            assert!(r["structuredContent"]["result"] == value);
        }
        f.pool().close().await;
    }
}

#[tokio::test]
async fn manifest_header_disagreement_is_a_compute_refusal_but_paging_uses_manifest_names() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    fake.done.as_mut().unwrap().outcome = Some(Outcome::Failure(Failure::new(
        FailureKind::EvidenceIncomplete,
        "header_mismatch",
        "private",
    )));
    let f = example(&url, &fake, |_| {}).await;
    sqlx::query("UPDATE evidence_artifacts SET manifest=jsonb_set(manifest,'{schema,columns,0,name}','\"other\"') WHERE tenant_id=$1 AND evidence_id=$2")
        .bind(TENANT).bind(&f.id).execute(f.pool()).await.unwrap();
    let page=f.rpc(Revision::Modern,"tools/call",json!({"name":"get_evidence","arguments":{"evidence_id":f.id,"rows":{"limit":2,"cursor":0}}})).await;
    assert_eq!(page["structuredContent"]["rows"][0]["other"], "west");
    let r = f.run().await;
    assert_eq!(problem_slug(&r), "evidence-incomplete");
    assert_eq!(r["structuredContent"]["reason"], "header_mismatch");
}

#[tokio::test]
async fn pages_and_the_shared_reader_preserve_literal_column_names_and_cells() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let names = ["__proto__", "quo\"te*/"];
    let csv = "\"__proto__\",\"quo\"\"te*/\"\n\"1\",\n\"2\",\"\"\n\"3\",\"one\ntwo\"\n";
    let table =
        munarium_core::evidence_csv::VerifiedCsvTable::parse(csv.as_bytes().to_vec(), 2).unwrap();
    let rows = table.page(0, 3, &names).unwrap();
    assert_eq!(rows[0][names[1]], Value::Null);
    assert_eq!(rows[1][names[1]], "");
    assert_eq!(rows[2][names[1]], "one\ntwo");
    let mut fake = worker();
    let d = fake.done.as_mut().unwrap();
    d.rows_read = 3;
    d.outcome = Some(Outcome::CanonicalJson(
        munarium_compute_wire::canonicalize(&serde_json::to_vec(&rows).unwrap()).unwrap(),
    ));
    let f = example(&url, &fake, |_| {}).await;
    let id = seal_csv(&f.app, &f.token, csv, names, 3).await;
    let page=f.rpc(Revision::Modern,"tools/call",json!({"name":"get_evidence","arguments":{"evidence_id":id,"rows":{"limit":3,"cursor":0}}})).await;
    let hash = format!("sha256:{}", hex::encode(Sha256::digest(csv.as_bytes())));
    let r=f.call(Revision::Modern,json!({"mode":"run","evidence_id":id,"artifact_hash":hash,"program":"(rows) => rows.map(r => r)"})).await;
    assert_eq!(r["isError"], false);
    assert_eq!(
        page["structuredContent"]["rows"],
        r["structuredContent"]["result"]
    );
    assert_eq!(fake.table_bytes(), csv.len() as u64);
}

#[tokio::test]
async fn invocation_access_and_interaction_are_content_free() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    let d = fake.done.as_mut().unwrap();
    d.outcome = Some(Outcome::Failure(Failure {
        line: Some(7),
        column: Some(2),
        ..Failure::new(FailureKind::ProgramFailed, "", "private cell")
    }));
    let f = example(&url, &fake, |_| {}).await;
    let r = f.run().await;
    assert_eq!(problem_slug(&r), "program-failed");
    assert_eq!(r["structuredContent"]["detail"], "private cell");
    assert_eq!(r["structuredContent"]["line"], 7);
    let good = example(&url, &worker(), |_| {}).await;
    assert_eq!(good.run().await["structuredContent"]["derived"], true);
    tokio::time::timeout(std::time::Duration::from_secs(5),async{
        loop{
            let n:i64=sqlx::query_scalar("SELECT count(*) FROM interactions WHERE tenant_id=$1 AND plane='mcp' AND request->>'tool'='compute_evidence'")
                .bind(TENANT).fetch_one(f.pool()).await.unwrap();
            if n>=2{break}
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT to_jsonb(i)::text FROM mcp_invocations i WHERE tenant_id=$1
        UNION ALL SELECT to_jsonb(c)::text FROM mcp_compute_completions c WHERE tenant_id=$1
        UNION ALL SELECT to_jsonb(a)::text FROM evidence_access a WHERE tenant_id=$1
        UNION ALL SELECT to_jsonb(t)::text FROM interactions t WHERE tenant_id=$1",
    )
    .bind(TENANT)
    .fetch_all(f.pool())
    .await
    .unwrap();
    assert!(rows.len() >= 8);
    for row in rows {
        for private in [
            "const counts",
            "private cell",
            "queued",
            "west",
            "east",
            &f.token,
            &good.token,
        ] {
            assert!(!row.contains(private), "audit contained content");
        }
    }
}

#[tokio::test]
async fn oversized_open_has_a_reason_without_downloading_the_table() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    sqlx::query("UPDATE evidence_artifacts SET manifest=jsonb_set(manifest,'{schema,columns,0,name}',to_jsonb(repeat('a',1048576))) WHERE tenant_id=$1")
        .bind(TENANT).execute(f.pool()).await.unwrap();
    let r = f
        .call(
            Revision::Modern,
            json!({"mode":"describe","evidence_id":f.id}),
        )
        .await;
    assert_eq!(r["structuredContent"]["computable"], false);
    assert_eq!(r["structuredContent"]["reason"], "invalid_columns");
    assert_eq!(problem_slug(&f.run().await), "evidence-not-computable");
    assert_eq!(fake.table_bytes(), 0);
}

#[tokio::test]
async fn coverage_is_the_same_in_describe_and_run_and_truncation_refuses_before_upload() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    sqlx::query("UPDATE evidence_artifacts SET manifest=jsonb_set(jsonb_set(manifest,'{completeness,rows_excluded}','2'),
         '{redaction}','{\"masked\":true,\"denied_columns\":[\"private\"]}') WHERE tenant_id=$1")
        .bind(TENANT).execute(f.pool()).await.unwrap();
    let describe = json!({"mode":"describe","evidence_id":f.id});
    let expected =
        json!({"truncated":false,"rows_excluded":2,"masked":true,"denied_columns":["private"]});
    for reply in [
        f.call(Revision::Modern, describe.clone()).await,
        f.run().await,
    ] {
        assert_eq!(reply["structuredContent"]["coverage"], expected);
    }
    sqlx::query("UPDATE evidence_artifacts SET manifest=jsonb_set(manifest,'{completeness,truncated}','true') WHERE tenant_id=$1")
        .bind(TENANT).execute(f.pool()).await.unwrap();
    let r = f.call(Revision::Modern, describe).await;
    assert_eq!(r["structuredContent"]["computable"], false);
    assert_eq!(r["structuredContent"]["reason"], "truncated");
    assert_eq!(problem_slug(&f.run().await), "evidence-incomplete");
    assert_eq!(fake.table_bytes(), CSV_BYTES.len() as u64);
}

#[tokio::test]
async fn configured_but_unreachable_keeps_the_tool_and_refuses_run() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |s| {
        s.compute = Some(crate::mcp_compute::test_config())
    })
    .await;
    assert!(crate::mcp_compute::worker_version(&f.app).await.is_none());
    let listing = f.rpc(Revision::Modern, "tools/list", json!({})).await;
    assert!(listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "compute_evidence"));
    assert_eq!(problem_slug(&f.run().await), "compute-unavailable");
    assert_eq!(fake.table_bytes(), 0);
}

#[tokio::test]
async fn oversized_resource_counters_are_unverified_replies_with_a_completion() {
    for field in ["fuel", "memory", "time", "run_time", "rows"] {
        let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
            return;
        };
        let mut fake = worker();
        let done = fake.done.as_mut().unwrap();
        let high = 1_u64 << 63;
        match field {
            "fuel" => done.fuel_used = high,
            "memory" => done.peak_memory_bytes = high,
            "time" => done.total_micros = high,
            "run_time" => {
                done.run_micros = high;
                done.total_micros = high
            }
            "rows" => done.rows_read = high,
            _ => unreachable!(),
        }
        let f = example(&url, &fake, |_| {}).await;
        let r = f.run().await;
        assert_eq!(problem_slug(&r), "compute-unavailable", "{field}");
        assert!(r["structuredContent"].get("result").is_none());
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM mcp_compute_completions WHERE tenant_id=$1 AND evidence_id=$2 AND outcome='failed' AND result_sha256 IS NULL AND worker IS NOT NULL AND fuel_used IS NULL AND peak_memory_bytes IS NULL AND worker_ms IS NULL AND rows_read IS NULL")
          .bind(TENANT).bind(&f.id).fetch_one(f.pool()).await.unwrap();
        assert_eq!(n, 1, "{field}");
        f.pool().close().await;
    }
}

#[tokio::test]
async fn empty_source_is_program_invalid_without_an_invocation_or_a_worker_call() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    let mut a = f.arguments();
    a["program"] = json!("");
    for revision in [Revision::Legacy, Revision::Modern] {
        let r = f.call(revision, a.clone()).await;
        assert_eq!(problem_slug(&r), "program-invalid");
    }
    assert_eq!(fake.table_bytes(), 0);
    let n:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM mcp_invocations)+(SELECT count(*) FROM mcp_compute_programs)+(SELECT count(*) FROM evidence_access WHERE kind='compute')")
        .fetch_one(f.pool()).await.unwrap();
    assert_eq!(n, 0);
}

// Several storage windows, and more than one request's working allowance.
fn long_table(rows: usize) -> String {
    let mut csv = String::from("\"dome\",\"state\"\n");
    for n in 0..rows {
        csv += &format!("\"{n:08}\",\"{}\"\n", "x".repeat(1000));
    }
    csv
}
impl Example {
    pub(super) async fn run_on(&self, id: &str, csv: &str) -> Value {
        let hash = format!("sha256:{}", hex::encode(Sha256::digest(csv)));
        self.call(
            Revision::Modern,
            json!({"mode":"run","evidence_id":id,"artifact_hash":hash,"program":PROGRAM}),
        )
        .await
    }
}

#[tokio::test]
async fn a_table_passes_through_without_a_share_of_the_request_memory() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    fake.done.as_mut().unwrap().rows_read = 4000;
    let f = example(&url, &fake, |_| {}).await;
    let csv = long_table(4000);
    let id = seal_csv(&f.app, &f.token, &csv, ["dome", "state"], 4000).await;
    // Every further copy of this table would be refused.
    let pool = &f.app.memory;
    let _others = pool.reserve(pool.limit as usize - csv.len()).unwrap();
    assert!(pool.copies(csv.len(), 2).is_err());
    let r = f.run_on(&id, &csv).await;
    assert_eq!(r["structuredContent"]["derived"], true, "{r}");
    assert_eq!(fake.table_bytes(), csv.len() as u64);
}

#[tokio::test]
async fn a_damaged_or_shortened_table_never_arrives_complete_and_frees_the_lease() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    fake.done.as_mut().unwrap().rows_read = 300;
    let f = example(&url, &fake, |_| {}).await;
    let csv = long_table(300);
    let id = seal_csv(&f.app, &f.token, &csv, ["dome", "state"], 300).await;
    let store = async |bytes: &[u8]| {
        sqlx::query("UPDATE source_blobs SET bytes=$1 WHERE octet_length(bytes)>1000")
            .bind(bytes)
            .execute(f.pool())
            .await
            .unwrap();
    };
    let len = csv.len();
    let mut last_byte = csv.clone().into_bytes();
    last_byte[len - 3] ^= 1;
    for stored in [&last_byte[..], &csv.as_bytes()[..len - 1]] {
        let before = fake.table_bytes();
        store(stored).await;
        let r = f.run_on(&id, &csv).await;
        assert_eq!(problem_slug(&r), "evidence-hash-mismatch");
        assert!(r["structuredContent"]["detail"]
            .as_str()
            .unwrap()
            .contains("stored"));
        let arrived = fake.table_bytes() - before;
        assert_eq!(arrived, 0, "staging must finish before transfer");
        let leases: i64 =
            sqlx::query_scalar("SELECT count(*) FROM cq_run WHERE token_place IS NOT NULL")
                .fetch_one(f.pool())
                .await
                .unwrap();
        assert_eq!(leases, 0);
    }
    // A program is kept exactly when it was sent.
    let programs: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_compute_programs")
        .fetch_one(f.pool())
        .await
        .unwrap();
    assert_eq!(programs, 0);
    store(csv.as_bytes()).await;
    let r = f.run_on(&id, &csv).await;
    assert_eq!(r["structuredContent"]["derived"], true, "{r}");
}

#[tokio::test]
async fn a_missing_object_is_refused_before_the_program_is_sent() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    sqlx::query("DELETE FROM source_blobs WHERE tenant_id=$1")
        .bind(TENANT)
        .execute(f.pool())
        .await
        .unwrap();
    assert_eq!(problem_slug(&f.run().await), "storage-error");
    let (refused, programs): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM mcp_compute_completions WHERE outcome='refused'),
                (SELECT count(*) FROM mcp_compute_programs)",
    )
    .fetch_one(f.pool())
    .await
    .unwrap();
    assert_eq!((refused, programs), (1, 0));
}
