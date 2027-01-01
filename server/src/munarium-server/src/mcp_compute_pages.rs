// SPDX-License-Identifier: Apache-2.0
use super::*;

async fn columns(f: &Example, count: usize, width: usize) {
    let columns: Vec<_> = (0..count)
        .map(|i| {
            json!({"id":format!("c{i}"),"name":format!("{i:0width$}"),"type":"string","nullable":true})
        })
        .collect();
    sqlx::query("UPDATE evidence_artifacts SET manifest=jsonb_set(manifest,'{schema,columns}',$1) WHERE tenant_id=$2")
        .bind(json!(columns)).bind(TENANT).execute(f.pool()).await.unwrap();
}

#[tokio::test]
async fn wide_describe_pages_are_complete_and_fit_both_revisions() {
    for max in [106496, DEFAULT_RESULT_MAX_BYTES] {
        let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
            return;
        };
        let fake = worker();
        let f = example(&url, &fake, |s| s.result_max_bytes = max).await;
        for (count, width) in [(100, 256), (300, 256), (1000, 256), (300, 512), (1000, 512)] {
            columns(&f, count, width).await;
            for revision in [Revision::Legacy, Revision::Modern] {
                let mut args = json!({"mode":"describe","evidence_id":f.id});
                let mut seen = 0;
                let mut sizes = Vec::new();
                let mut first = None;
                loop {
                    let response = f
                        .response(
                            revision,
                            "tools/call",
                            json!({"name":"compute_evidence","arguments":args}),
                        )
                        .await;
                    assert!(response.bytes.len() <= max);
                    sizes.push(response.bytes.len());
                    let d = &response.body["result"]["structuredContent"];
                    assert_eq!(d["computable"], true);
                    assert_eq!(d["total_columns"], count);
                    assert_eq!(d["artifact_hash"], HASH);
                    let metadata = (&d["limits"], &d["coverage"]);
                    assert!(d["limits"]["column_declaration_bytes"].as_u64().unwrap() > 0);
                    assert_eq!(d["coverage"]["truncated"], false);
                    let baseline =
                        first.get_or_insert_with(|| (metadata.0.clone(), metadata.1.clone()));
                    assert_eq!(metadata, (&baseline.0, &baseline.1));
                    let text = d["declarations"].as_str().unwrap();
                    assert!(
                        text.starts_with("type Row = {\n")
                            && text.contains("\n};\n")
                            && text.ends_with("=> Json;")
                    );
                    let before = seen;
                    for line in text.lines().skip(1).take_while(|s| *s != "};") {
                        assert!(line.starts_with(&format!(
                            "  readonly \"{seen:0width$}\": string | null;"
                        )));
                        seen += 1;
                    }
                    assert!(seen > before && seen <= count);
                    if seen == count {
                        assert!(d.get("next_column_offset").is_none());
                        break;
                    }
                    assert_eq!(d["next_column_offset"], seen);
                    args["artifact_hash"] = d["artifact_hash"].clone();
                    args["column_offset"] = d["next_column_offset"].clone();
                }
                if count <= 100 {
                    assert_eq!(sizes.len(), 1);
                }
                if count == 1000 {
                    assert!(sizes.len() > 1);
                }
                println!("MCP {revision:?} limit={max} columns={count} name_bytes={width} page_bytes={sizes:?}");
            }
        }
        assert_eq!(fake.table_bytes(), 0);
        f.pool().close().await;
    }
}

#[tokio::test]
async fn page_offsets_are_bound_to_the_manifest_and_excluded_from_run() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    let page = json!({"mode":"describe","evidence_id":f.id,"artifact_hash":HASH,"column_offset":1});
    for rev in [Revision::Legacy, Revision::Modern] {
        let reply = f.call(rev, page.clone()).await;
        let d = &reply["structuredContent"];
        let text = d["declarations"].as_str().unwrap();
        assert!(!text.contains("\"dome\"") && text.contains("\"state\""));
        assert_eq!(d["total_columns"], 2);
        assert!(d.get("next_column_offset").is_none());
        for offset in [
            json!(-1),
            json!("1"),
            json!(1.25),
            json!(null),
            json!(2),
            json!(3),
            json!(u64::MAX),
        ] {
            let mut bad = page.clone();
            bad["column_offset"] = offset;
            assert_eq!(problem_slug(&f.call(rev, bad).await), "invalid-input");
        }
        for key in ["column_offset", "artifact_hash"] {
            let mut bad = page.clone();
            bad.as_object_mut().unwrap().remove(key);
            assert_eq!(problem_slug(&f.call(rev, bad).await), "invalid-input");
        }
        let mut stale = page.clone();
        stale["artifact_hash"] = json!(format!("sha256:{}", "0".repeat(64)));
        assert_eq!(
            problem_slug(&f.call(rev, stale).await),
            "evidence-hash-mismatch"
        );
        let mut run = f.arguments();
        run["column_offset"] = json!(0);
        assert_eq!(problem_slug(&f.call(rev, run).await), "invalid-input");
    }
    assert_eq!(fake.table_bytes(), 0);
}

#[tokio::test]
async fn a_single_unpageable_column_prevents_describe_and_run_before_upload() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |s| s.result_max_bytes = 106496).await;
    // The oversized column comes last. A first page must not promise a usable table.
    sqlx::query("UPDATE evidence_artifacts SET manifest=jsonb_set(manifest,'{schema,columns,1,name}',to_jsonb(repeat('x',80000))) WHERE tenant_id=$1")
        .bind(TENANT).execute(f.pool()).await.unwrap();
    for rev in [Revision::Legacy, Revision::Modern] {
        for args in [json!({"mode":"describe","evidence_id":f.id}), f.arguments()] {
            let reply = f.call(rev, args).await;
            assert_eq!(problem_slug(&reply), "evidence-not-computable");
            let p = &reply["structuredContent"];
            assert_eq!(p["reason"], "column_name_too_long");
            assert_eq!(p["limit"], "column_declaration_bytes");
            assert!(p["detail"].as_str().unwrap().contains("encoded bytes"));
        }
    }
    assert_eq!(fake.table_bytes(), 0);
}

async fn denied(f: &Example, count: usize) {
    let names: Vec<_> = (0..count).map(|i| format!("{i:0256}")).collect();
    sqlx::query("UPDATE evidence_artifacts SET manifest=jsonb_set(manifest,'{redaction}',$1) WHERE tenant_id=$2")
        .bind(json!({"masked":true,"denied_columns":names})).bind(TENANT).execute(f.pool()).await.unwrap();
}

#[tokio::test]
async fn full_coverage_counts_names_before_upload_and_bounds_the_result() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    // A quote-heavy 873-byte canonical value occupies almost three times
    // that much space in a reply, including the MCP text copy.
    let result = json!(format!("{}x", "\"".repeat(435)));
    let canonical = serde_json::to_vec(&result).unwrap();
    assert_eq!(canonical.len(), 873);
    fake.done.as_mut().unwrap().outcome = Some(Outcome::CanonicalJson(canonical));
    let f = example(&url, &fake, |_| {}).await;
    let first = json!({"mode":"describe","evidence_id":f.id});
    let next = json!({"mode":"describe","evidence_id":f.id,"artifact_hash":HASH,"column_offset":1});
    assert_eq!(f.app.mcp.settings.result_max_bytes, 262144);
    for count in [486, 510] {
        denied(&f, count).await;
        for rev in [Revision::Legacy, Revision::Modern] {
            for a in [first.clone(), next.clone(), f.arguments()] {
                let reply = f.call(rev, a).await;
                assert_eq!(problem_slug(&reply), "result-too-large");
                let p = &reply["structuredContent"];
                let detail = p["detail"].as_str().unwrap();
                assert!(detail.contains(&format!("{count} denied column names")));
                assert!(detail.contains("MUNARIUM_MCP_RESULT_MAX_BYTES"));
                assert!(detail
                    .split_whitespace()
                    .filter_map(|v| v.parse::<usize>().ok())
                    .any(|n| n > 262144));
                assert!(p.get("coverage").is_none());
            }
        }
        assert_eq!(fake.table_bytes(), 0);
    }
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM mcp_invocations WHERE outcome='refused'),(SELECT count(*) FROM mcp_compute_completions WHERE outcome='refused' AND result_sha256 IS NULL),(SELECT count(*) FROM mcp_compute_programs)")
        .fetch_one(f.pool()).await.unwrap();
    assert_eq!(counts, (12, 4, 0));
    denied(&f, 485).await;
    for rev in [Revision::Legacy, Revision::Modern] {
        let reply = f.call(rev, first.clone()).await;
        let d = &reply["structuredContent"];
        let limit = d["limits"]["output_bytes"].as_u64().unwrap();
        assert!((873..=875).contains(&limit));
        assert_eq!(
            d["coverage"]["denied_columns"].as_array().unwrap().len(),
            485
        );
        let r = f.call(rev, f.arguments()).await;
        assert_eq!(r["structuredContent"]["result"], result);
        assert_eq!(r["structuredContent"]["coverage"], d["coverage"]);
        assert_eq!(r["structuredContent"]["derived"], true);
        println!("MCP {rev:?} default limit, 485 denied names of 256 bytes, output_bytes={limit}");
    }
}

#[tokio::test]
async fn the_worker_result_must_fit_the_limit_advertised_with_coverage() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    let canonical = serde_json::to_vec(&"x".repeat(874)).unwrap();
    fake.done.as_mut().unwrap().outcome = Some(Outcome::CanonicalJson(canonical));
    let f = example(&url, &fake, |_| {}).await;
    denied(&f, 485).await;
    for rev in [Revision::Legacy, Revision::Modern] {
        let d = f
            .call(rev, json!({"mode":"describe","evidence_id":f.id}))
            .await;
        assert!(
            d["structuredContent"]["limits"]["output_bytes"]
                .as_u64()
                .unwrap()
                < 876
        );
        let reply = f.call(rev, f.arguments()).await;
        assert_eq!(problem_slug(&reply), "program-limit");
        assert_eq!(reply["structuredContent"]["limit"], "output");
    }
}
