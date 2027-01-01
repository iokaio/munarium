// SPDX-License-Identifier: Apache-2.0
use super::*;
#[path = "certified_application_tests.rs"]
mod applications;
use munarium_access::AccessCtx;
use std::time::Duration;

impl Fixture {
    async fn access_for(&self, token: &str, uid: &str) -> AccessCtx {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        crate::rest::data_plane_access(&self.state, &headers, uid, "query")
            .await
            .unwrap()
    }

    async fn first(&self, token: &str, user: &str, decline: bool) -> (String, Value) {
        let sid = self
            .call(
                "POST",
                "/v1/runbooks/buy/sessions",
                token,
                user,
                Value::Null,
                200,
            )
            .await["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let turn = self
            .call(
                "POST",
                &format!("/v1/sessions/{sid}/turns"),
                token,
                user,
                json!({"query":QUESTION,"complete":true,"decline_certified":decline}),
                200,
            )
            .await;
        (sid, turn)
    }
}

// Compare the ordinary and reused turns through the real REST history and
// close handlers, plus the authority and projection used for an MCP report.
#[tokio::test]
async fn history_survives_retirement_under_the_same_retention_rules() {
    let url = database!();
    for event in [
        "rebuild",
        "withdraw",
        "policy",
        "hold",
        "deny",
        "purge",
        "narrow",
        "collection",
    ] {
        let f = Fixture::new(url.clone()).await;
        f.enable().await;
        let token = f.token("pat", 1, true, false).await;
        let (ordinary, answer) = f.first(&token, "pat", false).await;
        assert!(answer["completion"].get("certification").is_none());
        let id = f.list().await["items"][0]["id"].clone();
        f.certify(&id, "lee", 200).await;
        let (reused, hit) = f.first(&token, "pat", false).await;
        assert_eq!(hit["completion"]["certification"]["id"], id);
        assert_eq!(f.count(), 1);
        eprintln!("Transcript change {event}");
        let mut token = token;
        match event {
            "rebuild"=>{
                let retrieval=f.state.retrieval_for(&f.tenant).unwrap();
                retrieval.build_collection_index(&f.collection,600,1,true).await.unwrap();
                f.assert_removed(&id).await;
            },
            "withdraw"=>{f.call("POST",&format!("{LIST}/{id}/withdraw"),"reviewer","lee",json!({"reason":"Review again"}),200).await;},
            "policy"=>{
                let path=format!("/v1.2/collections/{}/governance",f.collection);
                let policy=f.call("GET",&path,"owner","pat",Value::Null,200).await;
                f.call("PUT",&path,"owner","pat",policy,200).await;
                f.assert_removed(&id).await;
            },
            "hold"=>f.change("INSERT INTO source_retention(tenant_id,source_id,path,hold) SELECT tenant_id,source_id,filename,true FROM sources WHERE tenant_id=$1").await,
            "deny"=>f.change("INSERT INTO source_retention(tenant_id,source_id,path,denied) SELECT tenant_id,source_id,filename,true FROM sources WHERE tenant_id=$1").await,
            "purge"=>f.change("INSERT INTO source_retention(tenant_id,source_id,path,denied,cleanup_state) SELECT tenant_id,source_id,filename,true,'completed' FROM sources WHERE tenant_id=$1").await,
            "narrow"=>token=f.token("pat",1,false,false).await,
            "collection"=>f.change("UPDATE collections SET compartments=ARRAY['restricted'] WHERE tenant_id=$1").await,
            _=>unreachable!(),
        }
        let access = f.access_for(&token, "pat").await;
        for sid in [&ordinary, &reused] {
            let expected = match event {
                "deny" | "purge" => 410,
                "narrow" if sid == &reused => 403,
                "collection" => 403,
                _ => 200,
            };
            let path = format!("/v1/sessions/{sid}");
            let read = f
                .call("GET", &path, &token, "pat", Value::Null, expected)
                .await;
            let report =
                match crate::mcp_tools::session_authority(&f.state, &access, sid, None).await {
                    Err(_) => None,
                    Ok(()) => crate::mcp_tools::session_projection(
                        &f.state,
                        &access,
                        json!({"session_id":sid}).as_object().unwrap(),
                    )
                    .await
                    .ok(),
                };
            // MCP additionally requires the full opening clearance, including
            // compartments that never occurred in the returned passages.
            let report_allowed = expected == 200 && event != "narrow";
            assert_eq!(report.is_some(), report_allowed, "report {event}");
            let closed = f
                .call(
                    "POST",
                    &format!("{path}/close"),
                    &token,
                    "pat",
                    Value::Null,
                    expected,
                )
                .await;
            if expected == 200 {
                assert_eq!(closed["state"], "closed");
                for record in [&read, &closed].into_iter().chain(report.as_ref()) {
                    let completion = &record["turns"][0]["completion"];
                    assert_eq!(completion["text"], TEXT);
                    assert_eq!(completion.get("certification").is_some(), sid == &reused);
                }
            } else if expected == 410 {
                assert!(read["type"].as_str().unwrap().ends_with("/source-denied"));
                assert!(closed["type"].as_str().unwrap().ends_with("/source-denied"));
            }
        }
    }
}

// The evidence writer holds the collection before the optional transaction
// locks its answer. Start the owner's trigger only after observing that wait.
// Its shorter detector interval makes the old cycle choose the owner.
#[tokio::test]
async fn evidence_writer_wins_the_two_connection_cycle() {
    let url = database!();
    for operation in ["review", "reuse", "review", "reuse"] {
        let f = Fixture::new(url.clone()).await;
        let id = f.certified_query().await;
        let mut writer = f.pool().begin().await.unwrap();
        sqlx::query("SET LOCAL deadlock_timeout='600ms'")
            .execute(&mut *writer)
            .await
            .unwrap();
        sqlx::query("SELECT id FROM collections WHERE tenant_id=$1 FOR UPDATE")
            .bind(&f.tenant)
            .fetch_one(&mut *writer)
            .await
            .unwrap();
        let decision = format!("{LIST}/{id}/withdraw");
        let (path, body) = if operation == "review" {
            (decision.as_str(), json!({"reason":"Check"}))
        } else {
            (
                QUERY,
                json!({"question":QUESTION,"collections":["manuals"]}),
            )
        };
        let req = Request::post(path)
            .header(
                "authorization",
                if operation == "review" {
                    "Bearer reviewer"
                } else {
                    "Bearer reader"
                },
            )
            .header("x-munarium-uid", "lee")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let request = f.router.clone().oneshot(req);
        let change = async {
            tokio::time::timeout(Duration::from_secs(5),async {
                loop {
                    let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_stat_activity WHERE pg_backend_pid()=ANY(pg_blocking_pids(pid)))")
                        .fetch_one(&mut *writer).await.unwrap();
                    if waiting {break;}
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.expect("certified transaction did not wait for owner");
            let write =
                sqlx::query("UPDATE collections SET access_level=access_level WHERE tenant_id=$1")
                    .bind(&f.tenant)
                    .execute(&mut *writer)
                    .await;
            if write.is_ok() {
                writer.commit().await.unwrap()
            } else {
                writer.rollback().await.unwrap()
            }
            write
        };
        let (write, response) = tokio::join!(change, request);
        let response = response.unwrap();
        assert_eq!(
            write
                .expect("owner update failed during certified operation")
                .rows_affected(),
            1
        );
        if operation == "review" {
            assert_eq!(response.status(), 409);
        } else {
            assert_eq!(response.status(), 200);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4000000).await.unwrap())
                    .unwrap();
            assert!(body.get("certification").is_none());
            assert_eq!(body["content"]["answer"], TEXT);
            assert_eq!(f.count(), 2);
        }
        f.assert_removed(&id).await;
    }
}

#[tokio::test]
async fn capture_abandons_a_busy_collection() {
    let f = Fixture::new(database!()).await;
    f.enable().await;
    let mut owner = f.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM collections WHERE tenant_id=$1 FOR UPDATE")
        .bind(&f.tenant)
        .fetch_one(&mut *owner)
        .await
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(3), f.query(QUESTION))
        .await
        .expect("capture waited for the owner");
    assert_eq!(response["content"]["answer"], TEXT);
    owner.commit().await.unwrap();
    assert_eq!(f.list().await["items"], json!([]));
}
