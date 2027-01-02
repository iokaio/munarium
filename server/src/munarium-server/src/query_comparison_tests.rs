// SPDX-License-Identifier: Apache-2.0
//! The conflict report of a single question, on REST and gRPC. Fictional text.
use super::*;
use pb::server_api_service_server::ServerApiService;

const QUESTION: &str = "orchid nebula";

async fn two_collections(url: String) -> Fixture {
    let f = fixture(url).await;
    indexed(
        &f.state,
        &f.tenant,
        "gamma",
        0,
        b"Fictional orchid nebula notes from the gamma archive.",
    )
    .await;
    let path = "/v1.2/vocabulary-settings";
    let headers = |b: axum::http::request::Builder| {
        b.uri(path)
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("x-munarium-uid", UID)
            .header("content-type", "application/json")
    };
    let get = headers(axum::http::Request::builder())
        .body(Body::empty())
        .unwrap();
    let reply = f.router.clone().oneshot(get).await.unwrap();
    let bytes = to_bytes(reply.into_body(), 1 << 20).await.unwrap();
    let mut settings: Value = serde_json::from_slice(&bytes).unwrap();
    settings["provider"] = json!("fixture");
    settings["auto_generate"] = json!(false);
    let put = headers(axum::http::Request::builder().method("PUT"))
        .body(Body::from(settings.to_string()))
        .unwrap();
    assert_eq!(f.router.clone().oneshot(put).await.unwrap().status(), 200);
    f
}

fn question(names: &[&str], option: Option<bool>) -> Value {
    let mut body = json!({"question": QUESTION, "collections": names});
    if let Some(on) = option {
        body["multi_collection"] = json!(on);
    }
    body
}

/// What the model received: the passages by their citation ID.
fn passages(prompt: &str) -> Vec<Value> {
    let body: Value = serde_json::from_str(prompt).unwrap();
    let text = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    serde_json::from_str::<Value>(text).unwrap()["passages"]
        .as_array()
        .unwrap()
        .clone()
}

fn quote(passage: &Value) -> &'static str {
    if passage["content"]["text"]
        .as_str()
        .unwrap()
        .contains("alpha")
    {
        "evidence from the alpha archive"
    } else {
        "notes from the gamma archive"
    }
}

impl Fixture {
    async fn ask(&self, body: &Value) -> (u16, Value) {
        let (status, bytes) = self.rest("/v1.2/query", body.clone()).await;
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn answers(&self, answer: &str, cited: &str, conflicts: Option<Value>) {
        let mut reply = json!({"status":"supported","answer":answer,
            "citations":[{"id":"p1","quote":cited}]});
        if let Some(pairs) = conflicts {
            reply["conflicts"] = pairs;
        }
        *self.reply.lock().unwrap() = Some(reply.to_string());
    }
}

#[tokio::test]
async fn a_question_without_the_option_keeps_its_bytes() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let f = two_collections(url).await;
    f.answers("Both archives are described.", "Fictional orchid", None);
    let mut seen = vec![];
    for option in [None, Some(false)] {
        let (status, reply) = f
            .rest("/v1.2/query", question(&["alpha", "gamma"], option))
            .await;
        let reply = String::from_utf8(reply).unwrap();
        assert_eq!(status, 200, "{reply}");
        assert!(!reply.contains("multi_collection"), "{reply}");
        let prompts = f.take_prompts();
        assert_eq!(prompts.len(), 1);
        for word in ["conflicts", "collection_name"] {
            assert!(!prompts[0].contains(word), "{word}");
        }
        seen.push((reply, prompts));
    }
    assert_eq!(seen[0], seen[1]);
}

#[tokio::test]
async fn a_question_reports_verified_conflicts_between_the_named_collections() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let f = two_collections(url).await;
    let body = question(&["alpha", "gamma"], Some(true));
    f.answers("Nothing yet.", "Fictional orchid", Some(json!([])));
    let (status, reply) = f.ask(&body).await;
    assert_eq!(status, 200, "{reply}");
    let empty = &reply["multi_collection"];
    assert_eq!(empty["conflicts"], json!([]));
    assert_eq!(empty["exhaustive"], false, "an empty list is no agreement");
    let prompts = f.take_prompts();
    assert_eq!(prompts.len(), 1, "no extra call");
    assert!(prompts[0].contains("Propose a conflict"));
    let sent = passages(&prompts[0]);
    let names: std::collections::BTreeSet<_> = sent
        .iter()
        .map(|p| p["collection_name"].as_str().unwrap())
        .collect();
    assert_eq!(names.into_iter().collect::<Vec<_>>(), ["alpha", "gamma"]);

    let side = |i: usize, q: &str| json!({"citation_id":format!("p{}", i + 1),"quote":q});
    let true_pair = json!({"left":side(0, quote(&sent[0])),"right":side(1, quote(&sent[1]))});
    f.answers(
        "First account [p1]. Second account [p2]. No citation.",
        quote(&sent[0]),
        Some(json!([
            true_pair,
            // Each of these is one unverified proposal and never a conflict.
            {"left":side(0, quote(&sent[1])),"right":side(1, quote(&sent[1]))},
            {"left":side(0, "an invented quotation"),"right":side(1, quote(&sent[1]))},
            {"left":{"citation_id":"hidden/rule#0","quote":"restricted"},"right":side(1, quote(&sent[1]))},
            {"left":side(0, quote(&sent[0])),"right":side(0, "Fictional orchid")},
        ])),
    );
    let (status, reply) = f.ask(&body).await;
    assert_eq!(status, 200, "{reply}");
    let report = &reply["multi_collection"];
    assert_eq!(report["compared"], json!(["alpha", "gamma"]));
    assert_eq!(report["not_searched"], json!([]));
    assert_eq!(report["partial"], false);
    assert_eq!(report["exhaustive"], false);
    assert_eq!(report["unverified"], 3, "{report}");
    let conflicts = report["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1, "{report}");
    assert_eq!(conflicts[0]["left"]["quote"], quote(&sent[0]));
    assert_eq!(conflicts[0]["right"]["quote"], quote(&sent[1]));
    for (i, passage) in sent.iter().enumerate() {
        assert_eq!(
            report["statements"][i]["citations"][0]["collection"],
            passage["collection_name"]
        );
    }
    assert_eq!(report["statements"][2]["uncited"], true);
    assert!(!reply.to_string().contains("hidden"));
    // Only p1 is a citation. The other side still needs its reference.
    for key in ["left", "right"] {
        let side = &conflicts[0][key];
        let found = reply["references"].as_array().unwrap().iter().any(|r| {
            r["chunk_id"] == side["chunk_id"]
                && r["index_version"] == side["index_version"]
                && r["collection_name"] == side["collection"]
        });
        assert!(found, "{key}: {reply}");
    }

    let mut request = tonic::Request::new(pb::ServerApiRequest {
        body: body.to_string().into_bytes(),
        ..Default::default()
    });
    for (name, value) in [
        ("authorization", format!("Bearer {TOKEN}")),
        ("munarium-uid", UID.to_owned()),
    ] {
        request.metadata_mut().insert(name, value.parse().unwrap());
    }
    let grpc = crate::grpc_api::ServerApiSvc::new(f.state.clone())
        .query_collections(request)
        .await
        .unwrap()
        .into_inner();
    let grpc: Value = serde_json::from_slice(&grpc.body).unwrap();
    assert_eq!(&grpc["multi_collection"], report);

    // The caller names each passage itself when it composes an answer.
    f.answers(
        "First account [p1]. Second account [p2].",
        quote(&sent[0]),
        Some(json!([true_pair])),
    );
    let references = reply["references"].as_array().unwrap();
    let sources: Vec<_> = sent
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let r = references
                .iter()
                .find(|r| r["collection_name"] == p["collection_name"])
                .unwrap();
            json!({"id":format!("mine-{i}"),"collection":r["collection_id"],
                "index_version":r["index_version"],"source_id":r["source_id"],
                "source_path":r["source_path"],"source_content_hash":r["source_content_hash"],
                "text":p["content"]["text"]})
        })
        .collect();
    let mut compose = json!({"question":QUESTION,"sources":sources,"multi_collection":true});
    let (status, bytes) = f.rest("/v1.2/answers", compose.clone()).await;
    let composed: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, 200, "{composed}");
    assert_eq!(
        composed["multi_collection"]["conflicts"],
        report["conflicts"]
    );
    assert_eq!(composed["references"].as_array().unwrap().len(), 2);
    compose.as_object_mut().unwrap().remove("multi_collection");
    f.answers("Plain.", quote(&sent[0]), None);
    let (status, bytes) = f.rest("/v1.2/answers", compose).await;
    assert_eq!(status, 200);
    assert!(!String::from_utf8(bytes)
        .unwrap()
        .contains("multi_collection"));
}

#[tokio::test]
async fn a_comparing_question_keeps_the_access_rules() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let f = two_collections(url).await;
    let pool = f.state.pg_pool().unwrap();
    // A reader at level 0 names a collection of level 5.
    let (reader, _) = munarium_access::issue(
        f.state.config.token_secret.as_ref().unwrap(),
        "reader",
        &f.tenant,
        0,
        vec![],
        vec![munarium_access::SCOPE_QUERY.into()],
        None,
        600,
        format!("tok-{}", uuid::Uuid::new_v4().simple()),
    )
    .unwrap();
    let ask = |names: &'static [&'static str]| {
        let request = axum::http::Request::post("/v1.2/query")
            .header("authorization", format!("Bearer {reader}"))
            .header("content-type", "application/json")
            .body(Body::from(question(names, Some(true)).to_string()))
            .unwrap();
        let router = f.router.clone();
        async move {
            let reply = router.oneshot(request).await.unwrap();
            let status = reply.status().as_u16();
            let bytes = to_bytes(reply.into_body(), 1 << 20).await.unwrap();
            (status, String::from_utf8(bytes.to_vec()).unwrap())
        }
    };
    let (hidden, text) = ask(&["alpha", "hidden"]).await;
    let (unknown, _) = ask(&["alpha", "never-created"]).await;
    assert_eq!((hidden, unknown), (404, 404), "{text}");
    assert!(f.take_prompts().is_empty());
    f.answers("Fine [p1].", "Fictional orchid", Some(json!([])));
    assert_eq!(ask(&["alpha", "gamma"]).await.0, 200);

    // Nothing was searched in a governed collection without a publication.
    f.take_prompts();
    indexed(
        &f.state,
        &f.tenant,
        "delta",
        0,
        b"Fictional orchid nebula notes from the delta archive.",
    )
    .await;
    sqlx::query(
        "INSERT INTO collection_governance(tenant_id,collection_id,revision,policy,actor_uid)
         SELECT tenant_id,id,1,$2,'curator' FROM collections WHERE tenant_id=$1 AND name='delta'",
    )
    .bind(&f.tenant)
    // Without a provider of its own, as alpha: different ones are refused.
    .bind(json!({"revision":1,"publications":[],"relations":[],"query":{}}))
    .execute(pool)
    .await
    .unwrap();
    let (status, text) = ask(&["alpha", "delta"]).await;
    let reply: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(status, 200, "{text}");
    let report = &reply["multi_collection"];
    assert_eq!(report["not_searched"], json!(["delta"]), "{text}");
    assert_eq!(report["partial"], true);

    // Access that ends while the model answers withholds the whole reply.
    let (raise, tenant) = (pool.clone(), f.tenant.clone());
    let late = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(move || {
            let (pool, tenant) = (raise.clone(), tenant.clone());
            async move {
                sqlx::query(
                    "UPDATE collections SET access_level=5 WHERE tenant_id=$1 AND name='gamma'",
                )
                .bind(tenant)
                .execute(&pool)
                .await
                .unwrap();
                Json(
                    json!({"done":true,"done_reason":"stop","message":{"role":"assistant",
                    "content":json!({"status":"supported","answer":"Late [p1].","conflicts":[],
                        "citations":[{"id":"p1","quote":"Fictional orchid"}]}).to_string()},
                    "prompt_eval_count":3,"eval_count":2}),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let _late = AbortOnDrop(tokio::spawn(async move {
        axum::serve(listener, late).await.unwrap()
    }));
    f.state
        .providers
        .apply(&f.tenant, &format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{ name: fixture }}\nspec:\n  provider: ollama\n  endpoint: {endpoint}\n  models: {{ fast: fixture, capable: fixture }}\n"
        ))
        .await
        .unwrap();
    let (status, text) = ask(&["alpha", "gamma"]).await;
    assert_eq!(status, 403, "{text}");
    assert!(!text.contains("gamma") && !text.contains("Late"), "{text}");
}
