// SPDX-License-Identifier: Apache-2.0
use super::*;
use prost::Message;

async fn comparison(f: &Fixture, name: &str, members: &str, options: &str) -> String {
    let members = members
        .split(',')
        .map(|member| format!("{{name: {member}, shape: article@1}}"))
        .collect::<Vec<_>>()
        .join(", ");
    let yaml = format!(
        r#"apiVersion: munarium.ioka.io/v1
kind: Runbook
metadata: {{name: {name}, version: 1}}
spec:
  collections: [{members}]
  models:
    tasks:
      completion: {{provider: fixture, tier: fast}}
  completion:
    promptTemplate: "{{query}}\n{{context}}"
    {options}
  steps: [{{buildIndex: {{}}}}]
"#
    );
    sqlx::query("INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, $2, $3)")
        .bind(&f.tenant)
        .bind(format!("{name}@1"))
        .bind(yaml)
        .execute(f.state.pg_pool().unwrap())
        .await
        .unwrap();
    f.session(name).await
}

#[tokio::test]
async fn multi_collection_legacy_bytes() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let f = fixture(url).await;
    let mut snapshots = vec![];
    for (name, options) in [("legacy", ""), ("disabled", "multiCollection: false")] {
        let id = comparison(&f, name, "alpha", options).await;
        let mut bytes = vec![];
        for suffix in ["", "/stream"] {
            let (status, raw) = f
                .rest(&format!("/v1/sessions/{id}/turns{suffix}"), turn(None))
                .await;
            assert_eq!(status, 200);
            let data = String::from_utf8(raw).unwrap().replace(&id, "session");
            assert!(!data.contains("multi_collection"));
            bytes.push(data);
        }
        let mut grpc = f.grpc(&id, "").await.unwrap();
        grpc.session_id = "session".into();
        let binary = grpc.encode_to_vec();
        snapshots.push((bytes, binary, f.take_prompts()));
    }
    assert_eq!(snapshots[0], snapshots[1]);
}

#[tokio::test]
async fn multi_collection_window_only_attributes_passages_in_the_prompt() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let f = fixture_with_window(url, Some(1350)).await;
    indexed(
        &f.state,
        &f.tenant,
        "gamma",
        0,
        b"Fictional orchid nebula notes from the gamma archive.",
    )
    .await;
    let id = comparison(
        &f,
        "bounded",
        "alpha,gamma",
        "multiCollection: true\n    maxTokens: 64",
    )
    .await;
    let (status, read) = f.unary(&id, json!({"query":"orchid nebula"})).await;
    assert_eq!(status, 200, "{read}");
    let hits = read["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    let label = |i: usize| {
        format!(
            "{}/{}",
            hits[i]["collection"].as_str().unwrap(),
            hits[i]["chunk_id"].as_str().unwrap()
        )
    };
    let (first, second) = (label(0), label(1));
    let quote = |i: usize| {
        if hits[i]["collection"] == "alpha" {
            "evidence from the alpha archive"
        } else {
            "notes from the gamma archive"
        }
    };
    *f.reply.lock().unwrap() = Some(
        json!({
            "answer":format!("First account [{first}]. Second account [{second}]."),
            "conflicts":[{"left":{"citation_id":first,"quote":quote(0)},
                          "right":{"citation_id":second,"quote":quote(1)}}]
        })
        .to_string(),
    );
    let (status, reply) = f.unary(&id, turn(None)).await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["hits"].as_array().unwrap().len(), 2);
    let calls = f.take_prompts();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains("Propose a conflict"));
    assert!(calls[0].contains(&first));
    assert!(!calls[0].contains(&second));
    let completion = &reply["completion"];
    assert_eq!(completion["model_context"]["passages_sent"], 1);
    assert_eq!(completion["model_context"]["passages_omitted"], 1);
    let report = &completion["multi_collection"];
    assert_eq!(report["compared"], json!([hits[0]["collection"]]));
    assert_eq!(report["not_searched"], json!([]));
    assert_eq!(
        report["statements"][0]["citations"][0]["chunk_id"],
        hits[0]["chunk_id"]
    );
    assert_eq!(report["statements"][1]["uncited"], true);
    assert_eq!(report["statements"][1]["citations"], json!([]));
    assert_eq!(report["conflicts"], json!([]));
    assert_eq!(report["unverified"], 1);

    // The question fits without the comparison instructions, but not with them.
    let (status, refusal) = f
        .unary(&id, json!({"query":"x".repeat(700),"complete":true}))
        .await;
    assert_eq!(status, 400, "{refusal}");
    assert!(refusal.to_string().contains("contextWindows"), "{refusal}");
    assert!(f.take_prompts().is_empty());
}

#[tokio::test]
async fn multi_collection_turns() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let f = fixture(url).await;
    indexed(
        &f.state,
        &f.tenant,
        "gamma",
        0,
        b"Fictional orchid nebula notes from the gamma archive.",
    )
    .await;
    let id = comparison(
        &f,
        "compare",
        "alpha,gamma,beta,hidden",
        "multiCollection: true",
    )
    .await;
    let (_, read) = f
        .unary(
            &id,
            json!({"query":"orchid nebula","collection_availability":"report"}),
        )
        .await;
    let label = |name: &str| {
        let hit = read["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["collection"] == name)
            .unwrap();
        format!("{name}/{}", hit["chunk_id"].as_str().unwrap())
    };
    let a = label("alpha");
    let g = label("gamma");
    let answer = format!("From alpha [{a}]. From gamma [{g}]. No citation.");
    *f.reply.lock().unwrap() = Some(
        json!({"answer":answer,"conflicts":[{
            "left":{"citation_id":a,"quote":"evidence from the alpha archive"},
            "right":{"citation_id":g,"quote":"notes from the gamma archive"}
        }]})
        .to_string(),
    );
    let (status, reply) = f.unary(&id, turn(Some("report"))).await;
    assert_eq!(status, 200, "{reply}");
    let report = &reply["completion"]["multi_collection"];
    assert_eq!(report["compared"], json!(["alpha", "gamma"]), "{reply}");
    assert_eq!(report["not_searched"], json!(["beta"]));
    assert_eq!(report["partial"], true);
    assert_eq!(report["exhaustive"], false);
    assert_eq!(
        report["statements"][0]["citations"][0]["collection"],
        "alpha"
    );
    assert_eq!(
        report["statements"][1]["citations"][0]["collection"],
        "gamma"
    );
    assert_eq!(report["statements"][2]["uncited"], true);
    assert_eq!(
        report["conflicts"][0]["left"]["quote"],
        "evidence from the alpha archive"
    );
    assert_eq!(reply["completion"]["text"], answer);
    assert!(!reply.to_string().contains("hidden"));
    assert_eq!(
        done(&f.stream(&id, turn(Some("report"))).await)["completion"]["multi_collection"],
        *report
    );
    let grpc = f
        .grpc(&id, "report")
        .await
        .unwrap()
        .completion
        .unwrap()
        .multi_collection
        .unwrap();
    assert!(grpc.partial && !grpc.exhaustive);
    assert_eq!(grpc.compared, ["alpha", "gamma"]);
    assert_eq!(grpc.not_searched, ["beta"]);
    assert_eq!(
        grpc.conflicts[0].left.as_ref().unwrap().quote,
        "evidence from the alpha archive"
    );
    assert_eq!(grpc.statements[1].citations[0].collection, "gamma");
    assert_eq!(f.unary(&id, turn(Some("require"))).await.0, 424);
    let history = op_get_session(&f.state, &f.tenant, &id).await.unwrap();
    assert_eq!(
        history.turns[1].completion.as_ref().unwrap()["multi_collection"],
        *report
    );
    // Replay the same two citations with gamma excluded by source path.
    let filtered = comparison(&f, "filtered", "alpha,gamma", "multiCollection: true").await;
    let filter = json!({"source_path_prefixes":["alpha"]});
    let mut request = turn(None);
    request["filter"] = filter.clone();
    let (status, reply) = f.unary(&filtered, request).await;
    assert_eq!(status, 200, "{reply}");
    let attribution = &reply["completion"]["multi_collection"];
    assert_eq!(attribution["compared"], json!(["alpha"]));
    assert_eq!(
        attribution["statements"][0]["citations"][0]["collection"],
        "alpha"
    );
    assert_eq!(attribution["statements"][1]["citations"], json!([]));
    assert_eq!(attribution["statements"][1]["uncited"], true);
    assert_eq!(attribution["conflicts"], json!([]));
    let stored = op_get_session(&f.state, &f.tenant, &filtered)
        .await
        .unwrap();
    let audit = stored.turns[0].completion.as_ref().unwrap();
    assert_eq!(audit["filter"], filter);
    assert_eq!(audit["multi_collection"], *attribution);
    let other = comparison(
        &f,
        "disclose",
        "alpha,gamma",
        "multiCollection: true\n    statementSupport: disclose",
    )
    .await;
    let (status, disclosed) = f.unary(&other, turn(None)).await;
    assert_eq!(status, 200, "{disclosed}");
    assert!(disclosed["completion"]["statement_support"].is_object());
    assert_eq!(
        disclosed["completion"]["multi_collection"]["conflicts"],
        report["conflicts"]
    );
    let strict = comparison(
        &f,
        "strict",
        "alpha,gamma",
        "multiCollection: true\n    statementSupport: refuse",
    )
    .await;
    assert_eq!(f.unary(&strict, turn(None)).await.0, 424);
    let stored = op_get_session(&f.state, &f.tenant, &strict).await.unwrap();
    let completion = stored.turns[0].completion.as_ref().unwrap();
    assert_eq!(completion["text"], "");
    assert!(completion.get("multi_collection").is_none());
    *f.reply.lock().unwrap() = Some("A statement without a citation.".into());
    for name in ["gamma", "alpha"] {
        sqlx::query("UPDATE collections SET access_level=5 WHERE tenant_id=$1 AND name=$2")
            .bind(&f.tenant)
            .bind(name)
            .execute(f.state.pg_pool().unwrap())
            .await
            .unwrap();
        let mut reader = AccessCtx::unrestricted(UID, &f.tenant);
        reader.level = 0;
        let error = crate::statement_support::check_history(&f.state, &reader, &history)
            .await
            .unwrap_err();
        assert!(
            matches!(error,KernelError::Forbidden(detail) if detail=="session access required")
        );
        let (status, next) = f.unary(&other, turn(None)).await;
        if name == "gamma" {
            assert_eq!(status, 200, "{next}");
            assert_eq!(
                next["completion"]["multi_collection"]["compared"],
                json!(["alpha"])
            );
        } else {
            assert_eq!(status, 403, "{next}");
        }
        assert!(!next.to_string().contains("gamma"));
    }
}
