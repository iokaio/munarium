// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::config::{AuthMode, StaticRole};
use munarium_core::retrieval::QueryExpansionRule;
use munarium_retrieval::expand_query;
use serde_json::json;

async fn fixture() -> Option<(Arc<AppState>, String, String)> {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").ok()?;
    let tenant = format!("terms-{}", uuid::Uuid::new_v4().simple());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        AuthMode::Static(vec![("editor".into(), tenant.clone(), StaticRole::Rw)]),
    )
    .await;
    state.fleet.set_environment(&tenant);
    crate::replica_fleet::beat(&state).await.unwrap();
    let id = collection(&state, &tenant, "manuals").await;
    Some((state, tenant, id))
}

async fn collection(state: &AppState, tenant: &str, name: &str) -> String {
    state.store_for(tenant).await.unwrap();
    state
        .retrieval_for(tenant)
        .unwrap()
        .ensure_collection(name, "text@1", 0, &[], None)
        .await
        .unwrap()
        .id
}

fn groups(n: usize, width: usize) -> Vec<Vec<String>> {
    (0..n)
        .map(|i| (0..width).map(|j| format!("g{i}p{j}")).collect())
        .collect()
}

fn full_phrase_text() -> Vec<Vec<String>> {
    // Seven ASCII bytes and 83 three-byte characters, 65,536 times.
    let filler = "文".repeat(83);
    (0..2048)
        .map(|g| {
            (0..32)
                .map(|p| format!("{:07}{filler}", g * 32 + p))
                .collect()
        })
        .collect()
}

#[test]
fn phrase_text_counts_utf8_bytes_at_the_collection_boundary() {
    let mut all = full_phrase_text();
    validate_groups(&all).unwrap();
    all[2047][31].push('x');
    assert!(validate_groups(&all)
        .unwrap_err()
        .to_string()
        .contains("vocabulary.bytes"));
}

#[tokio::test]
async fn an_extra_byte_in_one_splice_preserves_the_full_document_and_index() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let doc = Vocabulary {
        groups: full_phrase_text(),
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
    let mut changed = doc.groups[0].clone();
    changed[0].push('x');
    let (status, problem) = edit(
        &state,
        &c,
        json!({
            "revision":1, "group_offset":0, "group_remove_count":1, "groups":[changed]
        }),
    )
    .await;
    assert_eq!(status, 400);
    assert!(problem.to_string().contains("vocabulary.bytes"));
    assert_eq!(revision(&state, &t, &c).await.unwrap(), 1);
    assert_eq!(rows(&state, &t, &c).await, 65536);
}

#[tokio::test]
async fn question_reads_previous_revision_while_save_is_open() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let doc = Vocabulary {
        groups: groups(1, 3),
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
    let mut writer = state.pg_pool().unwrap().begin().await.unwrap();
    let next = Vocabulary {
        groups: vec![vec!["g0p0".into(), "new".into()]],
        ..Default::default()
    };
    sqlx::query(
        "UPDATE collection_vocabularies SET vocabulary=$3,revision=revision+1
                 WHERE tenant_id=$1 AND collection_id=$2",
    )
    .bind(&t)
    .bind(&c)
    .bind(sqlx::types::Json(&next))
    .execute(&mut *writer)
    .await
    .unwrap();
    let (rev, rules) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        Expansion::new("g0p0").rules(&state, &t, &c),
    )
    .await
    .expect("the question waited for the open save")
    .unwrap();
    assert_eq!(rev, 1);
    assert_eq!(expand_query("g0p0", &rules), "g0p0 g0p1 g0p2");
    index::build(&mut writer, &t, &c, 2, &next).await.unwrap();
    writer.commit().await.unwrap();
    let (rev, rules) = Expansion::new("g0p0").rules(&state, &t, &c).await.unwrap();
    assert_eq!(rev, 2);
    assert_eq!(expand_query("g0p0", &rules), "g0p0 new");
}

#[tokio::test]
async fn retirement_during_a_question_preserves_only_its_snapshot() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let doc = Vocabulary {
        groups: groups(1, 2),
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
    let pool = state.pg_pool().unwrap();
    let (mut reader, rev, lengths) = index::pin(pool, &t, &c).await.unwrap();
    let mode: (String, String) = sqlx::query_as(
        "SELECT current_setting('transaction_isolation'),current_setting('transaction_read_only')",
    )
    .fetch_one(&mut *reader)
    .await
    .unwrap();
    assert_eq!(mode, ("repeatable read".to_owned(), "on".to_owned()));
    assert_eq!((rev, lengths), (1, 1));
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        sqlx::query("UPDATE collections SET status='retired' WHERE tenant_id=$1 AND id=$2")
            .bind(&t)
            .bind(&c)
            .execute(pool),
    )
    .await
    .expect("the question blocked retirement")
    .unwrap();
    let phrases: Vec<String> = sqlx::query_scalar(
        "SELECT phrase FROM vocabulary_phrases
        WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3 ORDER BY phrase_no",
    )
    .bind(&t)
    .bind(&c)
    .bind(rev)
    .fetch_all(&mut *reader)
    .await
    .unwrap();
    assert_eq!(phrases, ["g0p0", "g0p1"]);
    reader.commit().await.unwrap();
    assert_eq!(rows(&state, &t, &c).await, 0);
    assert!(Expansion::new("g0p0").rules(&state, &t, &c).await.is_err());
}

async fn missing_heartbeat(state: &AppState, t: &str) {
    sqlx::query("DELETE FROM server_replica_heartbeats WHERE environment_id=$1")
        .bind(t)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn missing_replica_allows_switching_off_and_removing_whole_groups() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let doc = Vocabulary {
        groups: groups(203, 2),
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
    missing_heartbeat(&state, &t).await;
    let (status, body) = edit(&state, &c, json!({"revision":1,"enabled":false})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["enabled"], false);
    let (status, body) = edit(
        &state,
        &c,
        json!({"revision":2,"group_offset":1,"group_remove_count":1}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["groups"][1], json!(["g2p0", "g2p1"]));
    assert_eq!(body["groups"].as_array().unwrap().len(), 202);
    for count in [0, 1, 2] {
        let (status, problem) = edit(
            &state,
            &c,
            json!({"revision":3,"group_offset":0,
            "group_remove_count":count,"groups":[["changed","replacement"]]}),
        )
        .await;
        assert_eq!(status, 400);
        assert!(problem.to_string().contains("vocabulary.groups"));
    }
    let mut reordered = doc.groups[2..].to_vec();
    reordered.swap(0, 1);
    let (status, problem) = edit_with(
        &state,
        &c,
        axum::http::Method::PUT,
        json!({"revision":3,"enabled":false,"groups":reordered}),
    )
    .await;
    assert_eq!(status, 400);
    assert!(problem.to_string().contains("vocabulary.groups"));
    let (status, body) = edit_with(
        &state,
        &c,
        axum::http::Method::PUT,
        json!({"revision":3,"enabled":false,"groups":&doc.groups[2..]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["groups"], json!(&doc.groups[2..]));
}

#[tokio::test]
async fn missing_replica_refuses_growth_before_touching_the_document() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let doc = Vocabulary {
        groups: groups(200, 2),
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
    missing_heartbeat(&state, &t).await;
    let mut writer = state.pg_pool().unwrap().begin().await.unwrap();
    sqlx::query("SELECT revision FROM collection_vocabularies WHERE tenant_id=$1 AND collection_id=$2 FOR UPDATE")
        .bind(&t).bind(&c).fetch_one(&mut *writer).await.unwrap();
    let (status, problem) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        edit(
            &state,
            &c,
            json!({"revision":1,"group_offset":200,"groups":[["a","b"]]}),
        ),
    )
    .await
    .expect("refusal waited for the document write lock");
    assert_eq!(status, 400);
    assert!(problem.to_string().contains("vocabulary.groups"));
    writer.rollback().await.unwrap();
}

#[tokio::test]
async fn indexed_matches_equal_scanned_rules() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let mut doc = Vocabulary::default();
    for i in 1..=24 {
        let mut rows = groups(1 + (i * 73) % 197, 2 + (i * 7) % 11);
        rows.extend([
            vec!["Été".into(), "ΛΌΓΟΣ".into(), "!!!".into()],
            vec!["x-x".into(), "Istanbul".into(), "x x".into()],
            vec!["x/x".into(), "İzmir".into(), "café order".into()],
        ]);
        rows.rotate_left(i % 4);
        doc.groups = rows;
        doc = save(&state, &t, &c, &doc, doc.revision).await.unwrap();
        let scan: Vec<_> = doc
            .groups
            .iter()
            .map(|g| QueryExpansionRule {
                when_any: g.clone(),
                add_terms: g.clone(),
            })
            .collect();
        for q in [
            "  ÉTÉ x...X  ",
            "  unmatched  ",
            "ΛΌΓΟΣ café-order",
            "İZMIR",
            "x",
            "x x x",
            "!!!",
            "g0p0 G1p1",
            "CAfÉ order été",
            "λόγος g3p1 x-x",
        ] {
            let (_, indexed) = Expansion::new(q).rules(&state, &t, &c).await.unwrap();
            assert_eq!(expand_query(q, &indexed), expand_query(q, &scan), "{q} {i}");
            if q.contains("unmatched") {
                assert!(indexed.is_empty(), "read unrelated groups");
            }
        }
    }
}

#[tokio::test]
async fn future_request_revision_cannot_save_an_older_document() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let old = save(&state, &t, &c, &Vocabulary::default(), 0)
        .await
        .unwrap();
    let mut edit = old.clone();
    edit.groups = groups(1, 2);
    let winner = save(&state, &t, &c, &edit, old.revision).await.unwrap();
    assert!(save(&state, &t, &c, &old, winner.revision).await.is_err());
    assert_eq!(load(&state, &t, &c).await.unwrap().groups, edit.groups);
}

#[test]
fn both_maxima_and_named_refusals() {
    validate_groups(&groups(5000, 50)).unwrap();
    for (n, width, name) in [
        (5001, 2, "vocabulary.groups"),
        (1, 51, "vocabulary.phrases"),
    ] {
        assert!(validate_groups(&groups(n, width))
            .unwrap_err()
            .to_string()
            .contains(name));
    }
}

#[test]
fn partial_patch_requires_new_parser() {
    let request =
        json!({"revision":1,"group_offset":3,"group_remove_count":1,"groups":[["a","b"]]});
    // The previous shape refused unknown fields. A splice sent to an old
    // replica cannot silently replace the entire list.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PreviousPatch {
        revision: i64,
        enabled: Option<bool>,
        auto_generate: Option<bool>,
        groups: Option<Vec<Vec<String>>>,
    }
    let prior: PreviousPatch = serde_json::from_value(json!({"revision":1})).unwrap();
    assert_eq!(
        (
            prior.revision,
            prior.enabled,
            prior.auto_generate,
            prior.groups
        ),
        (1, None, None, None)
    );
    assert!(serde_json::from_value::<PreviousPatch>(request.clone()).is_err());
    assert!(
        serde_json::from_value::<VocabularyPatch>(request).is_ok(),
        "new parser"
    );
}

#[tokio::test]
async fn full_save_has_phrase_rows() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let doc = Vocabulary {
        groups: groups(1, 2),
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
    let present: bool = sqlx::query_scalar("SELECT to_regclass('vocabulary_phrases') IS NOT NULL")
        .fetch_one(state.pg_pool().unwrap())
        .await
        .unwrap();
    assert!(present);
}

async fn edit(
    state: &Arc<AppState>,
    c: &str,
    input: serde_json::Value,
) -> (u16, serde_json::Value) {
    edit_with(state, c, axum::http::Method::PATCH, input).await
}

async fn edit_with(
    state: &Arc<AppState>,
    c: &str,
    method: axum::http::Method,
    input: serde_json::Value,
) -> (u16, serde_json::Value) {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let request = Request::builder()
        .method(method)
        .uri(format!("/v1.2/collections/{c}/vocabulary"))
        .header("authorization", "Bearer editor")
        .header("content-type", "application/json")
        .header("x-munarium-uid", "test")
        .body(Body::from(input.to_string()))
        .unwrap();
    let start = std::time::Instant::now();
    let response = crate::rest::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    if bytes.len() > 1_000_000 {
        eprintln!(
            "append response {} bytes in {:?}",
            bytes.len(),
            start.elapsed()
        );
    }
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn splice_merges_checks_and_preserves_hidden_groups() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let doc = Vocabulary {
        groups: groups(3, 2),
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
    for input in [
        json!({"group_offset":4,"groups":[["a","b"]]}),
        json!({"group_offset":3,"group_remove_count":1}),
        json!({"group_remove_count":0}),
        json!({"group_offset":1,"groups":[]}),
        json!({"group_offset":1,"group_remove_count":1,"groups":[["g1p0","g1p1"]]}),
        json!({"group_offset":1,"groups":[["G0P0","x"]]}),
        json!({"group_offset":1,"group_remove_count":u64::MAX}),
    ] {
        let mut body = input;
        body["revision"] = json!(1);
        let (status, problem) = edit(&state, &c, body).await;
        assert_eq!(status, 400, "{problem}");
    }
    let (status, body) = edit(
        &state,
        &c,
        json!({"revision":1,"group_offset":1,"groups":[["a","b"]]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["groups"],
        json!([
            ["g0p0", "g0p1"],
            ["a", "b"],
            ["g1p0", "g1p1"],
            ["g2p0", "g2p1"]
        ])
    );
    let (_, body) = edit(
        &state,
        &c,
        json!({"revision":2,"group_offset":2,"group_remove_count":1}),
    )
    .await;
    assert_eq!(
        body["groups"],
        json!([["g0p0", "g0p1"], ["a", "b"], ["g2p0", "g2p1"]])
    );
    let (_, body) = edit(
        &state,
        &c,
        json!({"revision":3,"group_offset":0,"group_remove_count":2,"groups":[["a","b"]]}),
    )
    .await;
    assert_eq!(body["groups"], json!([["a", "b"], ["g2p0", "g2p1"]]));
    let (_, body) = edit(&state, &c, json!({"revision":4,"groups":[["new","only"]]})).await;
    assert_eq!(body["groups"], json!([["new", "only"]]));
}

#[tokio::test]
async fn append_reaches_both_limits() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let mut doc = Vocabulary {
        groups: groups(5000, 50),
        ..Default::default()
    };
    let last = doc.groups.pop().unwrap();
    save(&state, &t, &c, &doc, 0).await.unwrap();
    crate::replica_fleet::beat(&state).await.unwrap();
    let (status, body) = edit(
        &state,
        &c,
        json!({"revision":1,"group_offset":4999,"groups":[last]}),
    )
    .await;
    assert_eq!(status, 200, "{}", body["detail"]);
    assert_eq!(body["groups"].as_array().unwrap().len(), 5000);
    assert_eq!(body["groups"][4999], json!(last));
    let (status, body) = edit(
        &state,
        &c,
        json!({"revision":2,"group_offset":5000,"groups":[["a","b"]]}),
    )
    .await;
    assert_eq!(status, 400);
    assert!(body["detail"]
        .as_str()
        .unwrap()
        .contains("vocabulary.groups"));
}

#[tokio::test]
async fn add_terms_in_stored_order_then_report_the_cut() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let mut doc = Vocabulary {
        groups: groups(50, 50),
        ..Default::default()
    };
    let mut question = String::new();
    for (i, g) in doc.groups.iter_mut().enumerate() {
        question.push_str(&format!(" g{i}p0"));
        g[1] = format!("Term {i}");
    }
    old_write(&state, &t, &c, &doc).await;
    let expected = doc
        .groups
        .iter()
        .flat_map(|g| g.iter().skip(1))
        .take(2400)
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    let mut expansion = Expansion::new(&question);
    let (_, matches) = expansion.rules(&state, &t, &c).await.unwrap();
    assert!(expansion.truncated);
    assert!(crate::metrics::render(&state).contains("munarium_vocabulary_truncations_total 1"));
    let actual = expand_query(&question, &matches);
    assert_eq!(actual.len(), question.trim().len() + 1 + expected.len());
    assert_eq!(actual, format!("{} {expected}", question.trim()));
}

async fn old_write(state: &AppState, t: &str, c: &str, doc: &Vocabulary) {
    sqlx::query(
        "INSERT INTO collection_vocabularies(tenant_id,collection_id,vocabulary)
        VALUES ($1,$2,$3) ON CONFLICT(tenant_id,collection_id) DO UPDATE
        SET vocabulary=EXCLUDED.vocabulary,revision=collection_vocabularies.revision+1",
    )
    .bind(t)
    .bind(c)
    .bind(serde_json::to_value(doc).unwrap())
    .execute(state.pg_pool().unwrap())
    .await
    .unwrap();
}

#[tokio::test]
async fn fleet_recheck_uses_current_heartbeat_expiry() {
    let Some((state, t, _)) = fixture().await else {
        return;
    };
    let mut tx = state.pg_pool().unwrap().begin().await.unwrap();
    let large = groups(201, 2);
    check_fleet(&state.fleet, &mut tx, &large).await.unwrap();
    // Expiry falls after BEGIN but before the second check, with no sleep.
    sqlx::query(
        "UPDATE server_replica_heartbeats SET expires_at=now()+interval '1 microsecond'
                 WHERE environment_id=$1",
    )
    .bind(&t)
    .execute(&mut *tx)
    .await
    .unwrap();
    let error = check_fleet(&state.fleet, &mut tx, &large)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("vocabulary.groups"));
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn limits_match_the_live_fleet() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let report = || async {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;
        let r = crate::rest::router(state.clone())
            .oneshot(
                Request::get("/v1/limits")
                    .header("authorization", "Bearer editor")
                    .header("x-munarium-uid", "test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(r.into_body(), 1_000_000)
                .await
                .unwrap(),
        )
        .unwrap();
        let bytes = body["limits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "vocabulary.bytes")
            .unwrap();
        assert_eq!(bytes["fixed"], true);
        assert_eq!(bytes["unit"], "bytes");
        assert_eq!(bytes["class"], "request_acceptance");
        assert_eq!(bytes["maximum"], 16_777_216);
        body["limits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().unwrap().to_owned(),
                    row["value"].clone(),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let ready = report().await;
    assert_eq!(ready["vocabulary.bytes"], 16_777_216);
    assert_eq!(ready["vocabulary.groups"], 5000);
    assert_eq!(ready["vocabulary.phrases"], 50);
    assert_eq!(ready["vocabulary.additions"], 2400);
    sqlx::query("UPDATE server_replica_heartbeats SET capabilities='{}' WHERE environment_id=$1")
        .bind(&t)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
    let old = report().await;
    assert_eq!(old["vocabulary.bytes"], 16_777_216);
    assert_eq!(old["vocabulary.groups"], 200);
    assert_eq!(old["vocabulary.phrases"], 12);
    let doc = Vocabulary {
        groups: groups(201, 2),
        ..Default::default()
    };
    assert!(save(&state, &t, &c, &doc, 0)
        .await
        .unwrap_err()
        .to_string()
        .contains("vocabulary.groups"));
    let doc = Vocabulary {
        groups: groups(1, 13),
        ..Default::default()
    };
    assert!(save(&state, &t, &c, &doc, 0)
        .await
        .unwrap_err()
        .to_string()
        .contains("vocabulary.phrases"));
    let doc = Vocabulary {
        groups: groups(200, 12),
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
}

async fn rows(state: &AppState, t: &str, c: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM vocabulary_phrases WHERE tenant_id=$1 AND collection_id=$2",
    )
    .bind(t)
    .bind(c)
    .fetch_one(state.pg_pool().unwrap())
    .await
    .unwrap()
}

#[tokio::test]
async fn writers_repair_and_retirement() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let a = Vocabulary {
        groups: vec![vec!["a".into(), "one".into()]],
        ..Default::default()
    };
    let b = Vocabulary {
        groups: vec![vec!["a".into(), "two".into()]],
        ..Default::default()
    };
    let (left, right) = tokio::join!(save(&state, &t, &c, &a, 0), save(&state, &t, &c, &b, 0));
    assert_ne!(left.is_ok(), right.is_ok());
    let winner = left.or(right).unwrap();
    let (revision, pinned) = Expansion::new("a").rules(&state, &t, &c).await.unwrap();
    assert_eq!(revision, 1);
    let next = Vocabulary {
        groups: vec![vec!["a".into(), "updated".into()]],
        ..Default::default()
    };
    old_write(&state, &t, &c, &next).await;
    assert_eq!(
        expand_query("a", &pinned),
        format!("a {}", winner.groups[0][1])
    );
    let (revision, fresh) = Expansion::new("a").rules(&state, &t, &c).await.unwrap();
    assert_eq!(revision, 2);
    assert_eq!(expand_query("a", &fresh), "a updated");
    let pool = state.pg_pool().unwrap();
    let present: bool = sqlx::query_scalar("SELECT to_regclass('vocabulary_phrases') IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(present, "repair did not create phrase rows");
    assert_eq!(rows(&state, &t, &c).await, 2);
    sqlx::query(
        "DELETE FROM vocabulary_phrases WHERE tenant_id=$1 AND collection_id=$2 AND phrase_no=0",
    )
    .bind(&t)
    .bind(&c)
    .execute(pool)
    .await
    .unwrap();
    let mut one = Expansion::new("a");
    let mut two = Expansion::new("a");
    let (r1, r2) = tokio::join!(one.rules(&state, &t, &c), two.rules(&state, &t, &c));
    for result in [r1, r2] {
        assert_eq!(expand_query("a", &result.unwrap().1), "a updated");
    }
    assert_eq!(rows(&state, &t, &c).await, 2);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE collection_vocabularies SET vocabulary='{}', revision=revision+1 WHERE tenant_id=$1 AND collection_id=$2")
        .bind(&t).bind(&c).execute(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(rows(&state, &t, &c).await, 2);
    sqlx::query("UPDATE collections SET status='retired' WHERE tenant_id=$1 AND id=$2")
        .bind(&t)
        .bind(&c)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(rows(&state, &t, &c).await, 0);
}

#[tokio::test]
async fn scope_disabled_deleted_and_interrupted_build() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let other_t = format!("other-{t}");
    let other_c = collection(&state, &t, "south").await;
    let foreign = collection(&state, &other_t, "manuals").await;
    for (tenant, id, alias) in [
        (&t, &c, "north"),
        (&t, &other_c, "south"),
        (&other_t, &foreign, "elsewhere"),
    ] {
        let doc = Vocabulary {
            groups: vec![vec!["shared".into(), alias.into()]],
            ..Default::default()
        };
        save(&state, tenant, id, &doc, 0).await.unwrap();
    }
    for (tenant, id, alias) in [
        (&t, &c, "north"),
        (&t, &other_c, "south"),
        (&other_t, &foreign, "elsewhere"),
    ] {
        let (_, matches) = Expansion::new("shared")
            .rules(&state, tenant, id)
            .await
            .unwrap();
        assert_eq!(expand_query("shared", &matches), format!("shared {alias}"));
    }
    let pool = state.pg_pool().unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE collection_vocabularies SET revision=revision+1 WHERE tenant_id=$1 AND collection_id=$2")
        .bind(&t).bind(&c).execute(&mut *tx).await.unwrap();
    let partial = Vocabulary {
        groups: groups(128, 2),
        ..Default::default()
    };
    index::build(&mut tx, &t, &c, 2, &partial).await.unwrap();
    tx.rollback().await.unwrap();
    let (rev, matches) = Expansion::new("shared")
        .rules(&state, &t, &c)
        .await
        .unwrap();
    assert_eq!(rev, 1);
    assert_eq!(expand_query("shared", &matches), "shared north");
    let mut disabled = load(&state, &t, &c).await.unwrap();
    disabled.enabled = false;
    save(&state, &t, &c, &disabled, 1).await.unwrap();
    let (rev, matches) = Expansion::new("shared")
        .rules(&state, &t, &c)
        .await
        .unwrap();
    assert_eq!(rev, 2);
    assert!(matches.is_empty());
    sqlx::query("DELETE FROM collection_vocabularies WHERE tenant_id=$1 AND collection_id=$2")
        .bind(&t)
        .bind(&c)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(rows(&state, &t, &c).await, 0);
    assert_eq!(rows(&state, &t, &other_c).await, 2);
}

#[tokio::test]
async fn shared_budget_counts_additions_after_deduplication() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let c2 = collection(&state, &t, "copies").await;
    let mut doc = Vocabulary {
        groups: groups(48, 50),
        ..Default::default()
    };
    for (n, g) in doc.groups.iter_mut().enumerate() {
        g[0] = format!("same{}", ".".repeat(n + 1));
    }
    save(&state, &t, &c, &doc, 0).await.unwrap();
    let copy = Vocabulary {
        groups: vec![doc.groups[0].clone()],
        ..Default::default()
    };
    save(&state, &t, &c2, &copy, 0).await.unwrap();
    let mut expansion = Expansion::new("same");
    let (_, matched) = expansion.rules(&state, &t, &c).await.unwrap();
    assert_eq!(
        matched.iter().map(|g| g.add_terms.len()).sum::<usize>(),
        2400
    );
    assert!(!expansion.truncated);
    assert!(expansion.rules(&state, &t, &c2).await.unwrap().1.is_empty());
    assert!(!expansion.truncated);
    expansion.separate_pool();
    assert!(expansion.rules(&state, &t, &c2).await.unwrap().1.is_empty());
    assert!(expansion.truncated);
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_vocabulary_truncations_total", ""),
        1
    );
}

#[tokio::test]
async fn long_question_matches_across_batch_boundaries() {
    let Some((state, t, c)) = fixture().await else {
        return;
    };
    let phrase = vec!["ä"; 60].join("-");
    let doc = Vocabulary {
        groups: vec![
            vec![phrase.clone(), "last".into()],
            vec!["x ä".into(), "crossing".into()],
        ],
        ..Default::default()
    };
    save(&state, &t, &c, &doc, 0).await.unwrap();
    let q = format!("{}{}", "x ".repeat(1024), phrase);
    let (_, matched) = Expansion::new(&q).rules(&state, &t, &c).await.unwrap();
    assert_eq!(
        expand_query(&q, &matched),
        format!("{q} {phrase} last x ä crossing")
    );
}
