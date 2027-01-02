// SPDX-License-Identifier: Apache-2.0
use super::*;

impl Fixture {
    fn pool(&self) -> &sqlx::PgPool {
        self.state.pg_pool().unwrap()
    }
    async fn certified_query(&self) -> Value {
        self.enable().await;
        let q = self.query(QUESTION).await;
        assert!(q.get("certification").is_none());
        let list = self.list().await;
        let id = &list["items"].as_array().unwrap().last().unwrap()["id"];
        self.certify(id, "lee", 200).await;
        assert_eq!(self.query(QUESTION).await["certification"]["id"], *id);
        id.clone()
    }
    async fn change(&self, statement: &str) {
        let n = sqlx::query(statement)
            .bind(&self.tenant)
            .execute(self.pool())
            .await
            .unwrap()
            .rows_affected();
        assert!(n > 0, "{statement}");
    }
    async fn assert_removed(&self, id: &Value) {
        let state: (String, bool) = sqlx::query_as(
            "SELECT state,contents IS NULL FROM certified_answers WHERE tenant_id=$1 AND id=$2",
        )
        .bind(&self.tenant)
        .bind(id.as_i64())
        .fetch_one(self.pool())
        .await
        .unwrap();
        assert_eq!(state, ("invalid".into(), true));
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM certified_answer_events WHERE tenant_id=$1 AND answer_id=$2 AND action='invalidated'")
            .bind(&self.tenant).bind(id.as_i64()).fetch_one(self.pool()).await.unwrap();
        assert_eq!(n, 1);
    }
    pub(super) async fn token(&self, user: &str, level: i32, blue: bool, review: bool) -> String {
        let jti = uuid::Uuid::new_v4().to_string();
        let compartments: Vec<String> = if blue { vec!["blue".into()] } else { vec![] };
        let mut scopes = vec![munarium_access::SCOPE_QUERY.to_owned()];
        if review {
            scopes.push(munarium_access::SCOPE_REVIEW.to_owned());
        }
        sqlx::query("INSERT INTO access_tokens(tenant_id,jti,uid,access_level,compartments,scopes,issued_by,expires_at)
             VALUES($1,$2,$3,$4,$5,$6,'fixture',clock_timestamp()+interval '5 minutes')")
             .bind(&self.tenant).bind(&jti).bind(user).bind(level).bind(&compartments).bind(&scopes).execute(self.pool()).await.unwrap();
        munarium_access::issue(
            self.state.config.token_secret.as_ref().unwrap(),
            user,
            &self.tenant,
            level,
            compartments,
            scopes,
            None,
            300,
            jti,
        )
        .unwrap()
        .0
    }
}

#[path = "certified_current_tests.rs"]
mod current;

#[tokio::test]
async fn current_access_and_no_hint() {
    database!(url);
    let f = Fixture::new(url).await;
    f.change("UPDATE collections SET compartments=ARRAY['blue'] WHERE tenant_id=$1")
        .await;
    let id = f.certified_query().await;
    let allowed = f.token("jo", 1, true, false).await;
    let body = json!({"question":QUESTION,"collections":["manuals"]});
    let q = f
        .call("POST", QUERY, &allowed, "jo", body.clone(), 200)
        .await;
    assert_eq!(q["certification"]["id"], id);
    for (level, blue) in [(0, true), (1, false)] {
        let token = f.token("sam", level, blue, true).await;
        let hidden = f
            .call("POST", QUERY, &token, "sam", body.clone(), 404)
            .await;
        let mut ordinary = body.clone();
        ordinary["decline_certified"] = json!(true);
        assert_eq!(
            hidden,
            f.call("POST", QUERY, &token, "sam", ordinary, 404).await
        );
        assert!(!hidden.to_string().contains("certif"));
        assert_eq!(
            f.call("GET", LIST, &token, "sam", Value::Null, 200).await["items"],
            json!([])
        );
        f.call(
            "GET",
            &format!("{LIST}/{id}"),
            &token,
            "sam",
            Value::Null,
            404,
        )
        .await;
    }
    let before = f.count();
    f.change(
        "UPDATE access_tokens SET revoked_at=clock_timestamp() WHERE tenant_id=$1 AND uid='jo'",
    )
    .await;
    // With revocation enforcement off the regular query can still run. A
    // review may never rely on the stale registered grant.
    let q = f.call("POST", QUERY, &allowed, "jo", body, 200).await;
    assert!(q.get("certification").is_none());
    assert_eq!(f.count(), before + 1);
    let reviewer = f.token("lina", 1, true, true).await;
    let path = format!("{LIST}/{id}");
    assert_eq!(
        f.call("GET", &path, &reviewer, "lina", Value::Null, 200)
            .await["state"],
        "certified"
    );
    f.change(
        "UPDATE access_tokens SET revoked_at=clock_timestamp() WHERE tenant_id=$1 AND uid='lina'",
    )
    .await;
    f.call(
        "POST",
        &format!("{path}/withdraw"),
        &reviewer,
        "lina",
        json!({"reason":"Changed"}),
        404,
    )
    .await;
    assert_eq!(f.query(QUESTION).await["certification"]["id"], id);
}

#[tokio::test]
async fn filter_switch_and_identity() {
    database!(url);
    let f = Fixture::new(url.clone()).await;
    let id = f.certified_query().await;
    let result=f.call("POST",QUERY,"reader","pat",json!({"question":QUESTION,"collections":["manuals"],"filter":{"source_path_prefixes":["manuals/"]}}),200).await;
    assert!(result.get("certification").is_none());
    assert_eq!(f.count(), 2);
    // Use a real application exchange against this tenant and a second
    // replica. Its query cannot consume a personal certification.
    let (app_state, bearer) =
        crate::application_tests::query_application_at(&f.tenant, Some(url)).await;
    let app_id: String = sqlx::query_scalar(
        "SELECT application_id FROM application_registrations WHERE tenant_id=$1",
    )
    .bind(&f.tenant)
    .fetch_one(f.pool())
    .await
    .unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    let access = crate::rest::data_plane_access(&app_state, &headers, &app_id, "query")
        .await
        .unwrap();
    let collection = crate::governance_api::collection(&f.state, &f.tenant, "manuals")
        .await
        .unwrap();
    let pending =
        crate::certified::Question::prepare(&f.state, &access, QUESTION, None, &[collection], None)
            .await
            .unwrap();
    assert!(pending.reuse(&f.state, &access).await.unwrap().is_none());
    assert_eq!(f.query(QUESTION).await["certification"]["id"], id);
    assert_eq!(f.count(), 2);
    let path = format!("/v1.2/collections/{}/certified-answers", f.collection);
    f.call("PUT", &path, "reader", "pat", json!({"enabled":false}), 403)
        .await;
    f.call(
        "PUT",
        &path,
        "owner",
        "author",
        json!({"enabled":false}),
        200,
    )
    .await;
    f.assert_removed(&id).await;
    assert!(f.query(QUESTION).await.get("certification").is_none());
    f.enable().await;
    assert!(f.query(QUESTION).await.get("certification").is_none());
    assert_eq!(f.count(), 4);
}

#[tokio::test]
async fn source_and_statement_lifetimes() {
    database!(url);
    for action in [
        "INSERT INTO source_retention(tenant_id,source_id,path,hold) SELECT tenant_id,source_id,filename,true FROM sources WHERE tenant_id=$1",
        "INSERT INTO source_retention(tenant_id,source_id,path,denied,cleanup_state) SELECT tenant_id,source_id,filename,true,'completed' FROM sources WHERE tenant_id=$1",
        "DELETE FROM collection_sources WHERE tenant_id=$1",
        "UPDATE collection_chunks SET text='changed' WHERE tenant_id=$1 AND collection_id=$2",
    ]{
        let f=Fixture::new(url.clone()).await;
        let id=f.certified_query().await;
        if action.contains("collection_chunks") {
            let changed = sqlx::query(action).persistent(munarium_store_pg::session::named()).bind(&f.tenant).bind(&f.collection).execute(f.pool()).await.unwrap();
            assert!(changed.rows_affected() > 0);
        } else {
            f.change(action).await;
        }
        f.assert_removed(&id).await;
        if action.contains("collection_chunks") {
            sqlx::query("UPDATE collection_chunks SET text=$2 WHERE tenant_id=$1 AND collection_id=$3").persistent(munarium_store_pg::session::named()).bind(&f.tenant).bind(TEXT).bind(&f.collection).execute(f.pool()).await.unwrap();
            f.assert_removed(&id).await;
        }
        if !action.contains("denied"){
            let before=f.count();
            let r=f.query(QUESTION).await;
            assert!(r.get("certification").is_none());
            assert_eq!(f.count(),before+1);
        }
    }
    for action in [
        "UPDATE sessions SET state='expired' WHERE tenant_id=$1",
        "UPDATE session_turns SET completion=jsonb_set(completion,'{text}',to_jsonb('changed'::text)) WHERE tenant_id=$1",
        "DELETE FROM session_turns WHERE tenant_id=$1",
    ]{
        let f=Fixture::new(url.clone()).await;
        f.enable().await;
        f.turn(&f.session("pat").await,"pat",QUESTION).await;
        let id=f.list().await["items"][0]["id"].clone();
        f.certify(&id,"lee",200).await;
        f.change(action).await;
        f.assert_removed(&id).await;
        let r=f.turn(&f.session("lin").await,"lin",QUESTION).await;
        assert!(r["completion"].get("certification").is_none());
        assert_eq!(f.count(),2);
    }
}

#[tokio::test]
async fn lookup_at_two_catalogue_sizes() {
    database!(url);
    let f = Fixture::new(url).await;
    let id = f.certified_query().await;
    for (start, end) in [(2_i64, 10_i64), (11, 10000)] {
        sqlx::query("INSERT INTO certified_answers(tenant_id,author,collections,source_ids,claim_ids,rule,match_key,contents,state,reviewer,reviewed_at)
        SELECT tenant_id,author,collections,source_ids,claim_ids,rule,'other-'||n,contents,state,reviewer,reviewed_at
        FROM certified_answers CROSS JOIN generate_series($1::bigint,$2::bigint) n WHERE tenant_id=$3 AND id=$4")
            .bind(start).bind(end).bind(&f.tenant).bind(id.as_i64()).execute(f.pool()).await.unwrap();
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM certified_answers WHERE tenant_id=$1 AND state='certified'",
        )
        .bind(&f.tenant)
        .fetch_one(f.pool())
        .await
        .unwrap();
        assert_eq!(n, end);
        let mut times = Vec::new();
        for _ in 0..11 {
            let start = std::time::Instant::now();
            let q = f.query(QUESTION).await;
            times.push(start.elapsed().as_micros());
            assert_eq!(q["certification"]["id"], id);
        }
        times.sort_unstable();
        eprintln!("{end} certified answers, median of 11 local REST queries including evidence checks {} us",times[5]);
    }
    assert_eq!(f.count(), 1);
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM certified_answer_usage WHERE tenant_id=$1")
            .bind(&f.tenant)
            .fetch_one(f.pool())
            .await
            .unwrap();
    assert_eq!(n, 23);
}

#[tokio::test]
async fn facts_require_live_claims_and_static_authority() {
    use munarium_core::{storage::NewClaim, types::ClaimStatus};
    for (disputed, concurrent) in [(false, false), (true, false), (false, true), (true, true)] {
        database!(url);
        let f = Fixture::new(url).await;
        let store = f.state.store_for(&f.tenant).await.unwrap();
        let v = store.create_version(None, None).await.unwrap();
        let fact = NewClaim::fact("orders", "approver", "supervisor");
        let original = store.append_claim(&v, fact, Some(0)).await.unwrap();
        let retrieval=format!("  retrieval:\n    defaultResearchProfile: handbook\n    researchProfiles:\n      - name: handbook\n        layers:\n          - name: ledger\n            sources: [facts:{v}]\n            role: primary\n            requirement: required\n          - name: pages\n            sources: [manuals]\n            role: supporting\n            requirement: optional\n");
        sqlx::query("UPDATE runbooks SET yaml=replace(yaml,'  models:', $2 || '  models:') WHERE tenant_id=$1").bind(&f.tenant).bind(retrieval).execute(f.pool()).await.unwrap();
        f.enable().await;
        let first = f.turn(&f.session("pat").await, "pat", QUESTION).await;
        assert_eq!(first["completion"]["text"], TEXT);
        let list = f.list().await;
        let id = list["items"][0]["id"].clone();
        assert!(id.is_i64(), "No complete fact candidate: {first}");
        let reviewer = f.token("sam", 1, true, true).await;
        assert_eq!(
            f.call("GET", LIST, &reviewer, "sam", Value::Null, 200)
                .await["items"],
            json!([])
        );
        f.call(
            "POST",
            LIST,
            &reviewer,
            "sam",
            json!({"id":id,"reason":"Checked"}),
            404,
        )
        .await;
        f.certify(&id, "lee", 200).await;
        let hit = f.turn(&f.session("jo").await, "jo", QUESTION).await;
        assert_eq!(hit["completion"]["certification"]["id"], id);
        // Both stored turns name the memory version that the facts came from.
        let recorded: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT hierarchy->'layers'->0->>'memory_version' FROM session_turns
              WHERE tenant_id=$1 ORDER BY created_at",
        )
        .bind(&f.tenant)
        .fetch_all(f.pool())
        .await
        .unwrap();
        assert_eq!(recorded, [Some(v.clone()), Some(v.clone())]);
        // MCP accepts only capability tokens. They never reuse an answer with
        // facts, so its policy for lineages has nothing to check here.
        let bearer = f.token("jo", 1, true, false).await;
        let opened = f
            .call(
                "POST",
                "/v1/runbooks/buy/sessions",
                &bearer,
                "jo",
                Value::Null,
                200,
            )
            .await;
        let path = format!(
            "/v1/sessions/{}/turns",
            opened["session_id"].as_str().unwrap()
        );
        let ask = json!({"query": QUESTION, "complete": true});
        let fresh = f.call("POST", &path, &bearer, "jo", ask, 200).await;
        assert_eq!(fresh["completion"]["text"], TEXT);
        assert!(fresh["completion"].get("certification").is_none());
        let next = f.session("jo").await;
        let miss = if concurrent {
            // Hold the ledger projection write open to observe the specific
            // interleaving. The sequential cases use the normal append API.
            let mut tx = f.pool().begin().await.unwrap();
            sqlx::query("UPDATE lineage_heads SET current_seq=current_seq+1 WHERE tenant_id=$1")
                .bind(&f.tenant)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("INSERT INTO claims(tenant_id,id,version_id,seq,claim_type,subject,key,value,status,provenance,supersedes_id)
                SELECT tenant_id,'changed',version_id,seq+1,claim_type,subject,key,'finance',
                    CASE WHEN $3 THEN 'disputed' ELSE 'accepted' END,provenance,
                    CASE WHEN $3 THEN NULL ELSE id END
                FROM claims WHERE tenant_id=$1 AND id=$2")
                .bind(&f.tenant).bind(&original.id).bind(disputed).execute(&mut *tx).await.unwrap();
            concurrent_question(tx, f.turn(&next, "jo", QUESTION)).await
        } else {
            let mut replacement = NewClaim::fact("orders", "approver", "finance");
            if disputed {
                replacement.status = ClaimStatus::Disputed;
            } else {
                replacement.supersedes_id = Some(original.id);
            }
            store.append_claim(&v, replacement, Some(1)).await.unwrap();
            f.turn(&next, "jo", QUESTION).await
        };
        assert!(miss["completion"].get("certification").is_none());
        f.assert_removed(&id).await;
    }
}

#[tokio::test]
async fn same_ordinal_and_new_runbook() {
    database!(url);
    let f = Fixture::new(url).await;
    f.enable().await;
    f.turn(&f.session("pat").await, "pat", QUESTION).await;
    let id = f.list().await["items"][0]["id"].clone();
    f.certify(&id, "lee", 200).await;
    let session = f.session("joe").await;
    // Both requests race for the same certified answer. A contender can time
    // out and take the ordinary path. Hold only the model's reply so that it
    // cannot take ordinal 1 before the certified transaction commits.
    let hold = f.model_reply.write().await;
    let one = f.turn(&session, "joe", QUESTION);
    let two = f.turn(&session, "joe", QUESTION);
    tokio::pin!(one, two);
    let (one, two) = tokio::time::timeout(std::time::Duration::from_secs(5), async move {
        tokio::select! {
            first = &mut one => (first, two),
            first = &mut two => (first, one),
        }
    })
    .await
    .expect("neither turn completed while the model reply was held");
    drop(hold);
    let two = two.await;
    let mut turns = [one, two];
    turns.sort_by_key(|t| t["ordinal"].as_u64());
    assert_eq!(turns[0]["completion"]["certification"]["id"], id);
    assert_eq!(turns[1]["ordinal"], 2);
    assert!(turns[1]["completion"].get("certification").is_none());
    f.change("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) SELECT tenant_id,'buy@2',replace(yaml,'version: 1','version: 2') FROM runbooks WHERE tenant_id=$1").await;
    let next = f.session("joe").await;
    let reply = f.turn(&next, "joe", QUESTION).await;
    assert!(reply["completion"].get("certification").is_none());
    assert_eq!(f.count(), 3);
}

// Observe in the owner's backend. The client runtime can be descheduled for
// the entire 250 ms lock wait. Refresh activity for newly opened connections,
// and require this fixture's RowShareLock on certified_answers, not a later
// capture that can also wait for evidence after reuse has given up.
async fn wait_for_certified_request(owner: &mut sqlx::PgConnection, seconds: u32) {
    sqlx::raw_sql(&format!(
        "DO $wait$
         DECLARE deadline timestamptz := clock_timestamp() + interval '{seconds} seconds';
         BEGIN
           LOOP
             PERFORM pg_stat_clear_snapshot();
             EXIT WHEN EXISTS (
               SELECT FROM pg_stat_activity a JOIN pg_locks l USING (pid)
               WHERE a.application_name = current_setting('application_name')
                 AND l.relation = 'certified_answers'::regclass
                 AND l.mode = 'RowShareLock' AND l.granted
                 AND pg_backend_pid() = ANY(pg_blocking_pids(a.pid))
             );
             IF clock_timestamp() >= deadline THEN
               RAISE EXCEPTION 'certified request did not wait for this owner';
             END IF;
             PERFORM pg_sleep(0.005);
           END LOOP;
         END $wait$"
    ))
    .execute(owner)
    .await
    .unwrap();
}

async fn concurrent_question(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    ask: impl std::future::Future<Output = Value>,
) -> Value {
    // Wait for the request's row lock, not for a guessed network delay.
    tokio::pin!(ask);
    tokio::select! {
        biased;
        _ = wait_for_certified_request(&mut tx, 15) => {},
        early = &mut ask => panic!("question completed before the evidence transaction: {early}"),
    }
    tx.commit().await.unwrap();
    ask.await
}

#[tokio::test]
async fn evidence_change_while_question_is_running() {
    database!(url);
    for (action,status) in [
        ("UPDATE sources SET content_hash='new-version' WHERE tenant_id=$1",200),
        ("DELETE FROM collection_sources WHERE tenant_id=$1",200),
        ("INSERT INTO source_retention(tenant_id,source_id,path,hold) SELECT tenant_id,source_id,filename,true FROM sources WHERE tenant_id=$1",200),
        ("INSERT INTO source_retention(tenant_id,source_id,path,denied,cleanup_state) SELECT tenant_id,source_id,filename,true,'completed' FROM sources WHERE tenant_id=$1",410),
        ("UPDATE collections SET compartments=ARRAY['blue'] WHERE tenant_id=$1",403)
    ] {
        let f = Fixture::new(url.clone()).await;
        let id = f.certified_query().await;
        let mut tx = f.pool().begin().await.unwrap();
        sqlx::query(action)
            .bind(&f.tenant)
            .execute(&mut *tx)
            .await
            .unwrap();
        eprintln!("Concurrent evidence edit {action}");
        let ask = f.call(
            "POST", QUERY, "reader", "pat",
            json!({"question":QUESTION,"collections":["manuals"]}), status,
        );
        let answer = concurrent_question(tx,ask).await;
        match status {
            403 => assert_eq!(answer["detail"],"forbidden: collection scope or governance changed during query"),
            410 => assert!(answer["type"].as_str().unwrap().ends_with("/source-denied")),
            _ => assert_eq!(answer["content"]["answer"],TEXT),
        }
        assert!(answer.get("certification").is_none());
        f.assert_removed(&id).await;
        // Governance and retention are rechecked before composition.
        assert_eq!(f.count(),if status == 200 {2}else{1});
    }
}

#[tokio::test]
async fn changed_statement_while_question_is_running() {
    database!(url);
    let f = Fixture::new(url).await;
    f.enable().await;
    let first = f.session("pat").await;
    f.turn(&first, "pat", QUESTION).await;
    let id = f.list().await["items"][0]["id"].clone();
    f.certify(&id, "lee", 200).await;
    let next = f.session("jo").await;
    let mut tx = f.pool().begin().await.unwrap();
    sqlx::query("UPDATE session_turns SET completion=jsonb_set(completion,'{text}',to_jsonb('changed'::text))
                WHERE tenant_id=$1 AND session_id=$2 AND ordinal=1")
        .bind(&f.tenant).bind(first).execute(&mut *tx).await.unwrap();
    let answer = concurrent_question(tx, f.turn(&next, "jo", QUESTION)).await;
    assert!(answer["completion"].get("certification").is_none());
    f.assert_removed(&id).await;
    assert_eq!(f.count(), 2);
}

#[tokio::test]
async fn publication_member_access_and_collection_set() {
    database!(url);
    let f = Fixture::new(url).await;
    f.change("UPDATE collections SET compartments=ARRAY['blue'] WHERE tenant_id=$1")
        .await;
    let retrieval = f.state.retrieval_for(&f.tenant).unwrap();
    let parent = retrieval
        .ensure_collection("handbook", "text@1", 1, &[], None)
        .await
        .unwrap();
    let (index, hash): (String, String) = sqlx::query_as(
        "SELECT index_version_id,source_hash FROM collection_chunks WHERE tenant_id=$1 AND collection_id=$2",
    )
    .persistent(munarium_store_pg::session::named())
    .bind(&f.tenant)
    .bind(&f.collection)
    .fetch_one(f.pool())
    .await
    .unwrap();
    let path = format!("/v1.2/collections/{}/governance", parent.id);
    let mut policy = f.call("GET", &path, "owner", "pat", Value::Null, 200).await;
    policy["publications"] = json!([{"id":"current","document_id":"purchase","collection":f.collection,
            "index_version":index,"source_id":f.source,"source_content_hash":hash,
            "effective_from":"2020-01-01","published_at":"2020-01-01T00:00:00Z","state":"approved"}]);
    f.call("PUT", &path, "owner", "pat", policy, 200).await;
    f.call(
        "PUT",
        "/v1.2/collections/handbook/certified-answers",
        "owner",
        "pat",
        json!({"enabled":true}),
        200,
    )
    .await;
    let body = json!({"question":QUESTION,"collections":["handbook"]});
    let ordinary = f
        .call("POST", QUERY, "reader", "pat", body.clone(), 200)
        .await;
    assert_eq!(f.list().await["items"], json!([]));
    f.enable().await;
    assert_eq!(
        f.call("POST", QUERY, "reader", "pat", body.clone(), 200)
            .await,
        ordinary
    );
    let id = f.list().await["items"][0]["id"].clone();
    assert!(id.is_i64(), "{ordinary}");
    f.certify(&id, "lee", 200).await;
    let restricted = f.token("sam", 1, false, true).await;
    let denied = f
        .call("POST", QUERY, &restricted, "sam", body.clone(), 200)
        .await;
    assert_eq!(denied, ordinary);
    assert_eq!(
        f.call("GET", LIST, &restricted, "sam", Value::Null, 200)
            .await["items"],
        json!([])
    );
    let allowed = f.token("jo", 1, true, false).await;
    let hit = f
        .call("POST", QUERY, &allowed, "jo", body.clone(), 200)
        .await;
    assert_eq!(hit["certification"]["id"], id);
    assert_eq!(f.count(), 3);
    assert!(f.query(QUESTION).await.get("certification").is_none());
    let both = f
        .call(
            "POST",
            QUERY,
            "reader",
            "pat",
            json!({"question":QUESTION,"collections":["handbook","manuals"]}),
            200,
        )
        .await;
    assert!(both.get("certification").is_none());
    assert_eq!(f.count(), 5);
}

#[tokio::test]
async fn named_rpc_review_and_usage() {
    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    database!(url);
    let f = Fixture::new(url).await;
    let grpc = crate::grpc_api::ServerApiSvc::new(f.state.clone());
    let rpc = |token: &str, user: &str, body: Value, item: Option<&str>| {
        let mut r = tonic::Request::new(pb::ServerApiRequest {
            body: serde_json::to_vec(&body).unwrap(),
            ..Default::default()
        });
        r.metadata_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        r.metadata_mut()
            .insert("munarium-uid", user.parse().unwrap());
        if let Some(id) = item {
            r.get_mut().path_parameters.insert("id".into(), id.into());
        }
        r
    };
    let json_response = |r: tonic::Response<pb::ServerApiResponse>| {
        serde_json::from_slice::<Value>(&r.into_inner().body).unwrap()
    };
    let enabled = grpc
        .set_certified_answers(rpc(
            "owner",
            "pat",
            json!({"enabled":true}),
            Some("manuals"),
        ))
        .await
        .unwrap();
    assert_eq!(json_response(enabled)["enabled"], true);
    let body = json!({"question":QUESTION,"collections":["manuals"]});
    grpc.query_collections(rpc("reader", "pat", body.clone(), None))
        .await
        .unwrap();
    let list = json_response(
        grpc.list_certified_answers(rpc("reviewer", "lee", Value::Null, None))
            .await
            .unwrap(),
    );
    let id = &list["items"][0]["id"];
    assert!(id.is_i64(), "{list}");
    let mark = json_response(
        grpc.certify_answer(rpc(
            "reviewer",
            "lee",
            json!({"id":id,"reason":"Checked the manual"}),
            None,
        ))
        .await
        .unwrap(),
    );
    assert_eq!(mark["state"], "certified");
    let key = id.to_string();
    let detail = json_response(
        grpc.get_certified_answer(rpc("reviewer", "lee", Value::Null, Some(&key)))
            .await
            .unwrap(),
    );
    assert_eq!(detail["reason"], "Checked the manual");
    let answer = json_response(
        grpc.query_collections(rpc("reader", "pat", body, None))
            .await
            .unwrap(),
    );
    assert_eq!(answer["certification"]["id"], *id);
    assert_eq!(f.count(), 1);
    let withdrawn = json_response(
        grpc.withdraw_certified_answer(rpc(
            "reviewer",
            "lee",
            json!({"reason":"Recheck"}),
            Some(&key),
        ))
        .await
        .unwrap(),
    );
    assert_eq!(withdrawn["state"], "withdrawn");
    assert_eq!(withdrawn["history"].as_array().unwrap().len(), 2);
    // Interaction retention is independent. The usage counter must still
    // represent this successful query once the interaction rows are gone.
    f.change("DELETE FROM interactions WHERE tenant_id=$1")
        .await;
    for group in ["uid", "collection"] {
        let rows = crate::reports_api::op_usage(&f.state, &f.tenant, group, None, None)
            .await
            .unwrap();
        assert!(
            rows.iter().any(|r| r.certified_answers == Some(1)
                && r.completion_input_tokens == 0
                && r.completion_output_tokens == 0),
            "{group} {rows:?}"
        );
    }
}

impl Fixture {
    async fn console(&self, path: &str, form: Option<&str>, view: bool, expected: u16) -> String {
        self.console_as("reviewer", path, form, view, expected)
            .await
    }
    async fn console_as(
        &self,
        token: &str,
        path: &str,
        form: Option<&str>,
        view: bool,
        expected: u16,
    ) -> String {
        let mut builder = if form.is_some() {
            Request::post(path)
        } else {
            Request::get(path)
        };
        if view {
            builder = builder.header(crate::dashboard::VIEW_ONLY_HEADER, "1");
        }
        let r = builder
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(form.unwrap_or_default().to_owned()))
            .unwrap();
        let response = self.router.clone().oneshot(r).await.unwrap();
        assert_eq!(response.status(), expected, "{path}");
        String::from_utf8(
            to_bytes(response.into_body(), 4_000_000)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    }
}

#[tokio::test]
async fn console_review_needs_confirmation_and_writes_once() {
    database!(url);
    let f = Fixture::new(url).await;
    f.enable().await;
    f.query(QUESTION).await;
    let id = f.list().await["items"][0]["id"].as_i64().unwrap();
    let path = format!("/admin/reviews/answer-{id}");
    let list = f.console("/admin/reviews", None, false, 200).await;
    assert!(list.contains("Certified answers") && list.contains(&path));
    let read_only = f.console(&path, None, true, 200).await;
    assert!(read_only.contains(TEXT) && !read_only.contains("Certify answer"));
    let page = f.console(&path, None, false, 200).await;
    let field = |html: &str, name: &str| {
        html.split_once(&format!("name=\"{name}\" value=\""))
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_string()
    };
    let csrf = field(&page, "_csrf");
    for action in ["certify", "withdraw"] {
        let body = format!("_csrf={csrf}&name=lee&action={action}&reason=Compared");
        f.console(&path, Some(&body), true, 403).await;
        f.console(&path, Some(&body.replace(&csrf, "wrong")), false, 403)
            .await;
        let preview = f.console(&path, Some(&body), false, 200).await;
        let plan = field(&preview, "plan");
        let confirm = format!("{body}&plan={plan}&confirm=answer-{id}");
        f.console(
            &path,
            Some(&confirm.replace("Compared", "Changed")),
            false,
            409,
        )
        .await;
        f.console(&path, Some(&confirm), false, 200).await;
        f.console(&path, Some(&confirm), false, 409).await;
    }
    let detail = f
        .call(
            "GET",
            &format!("{LIST}/{id}"),
            "reviewer",
            "lee",
            Value::Null,
            200,
        )
        .await;
    assert_eq!(detail["state"], "withdrawn");
    assert_eq!(detail["history"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn needs_attention_counts_withdrawn_answers_until_a_review_is_recorded() {
    use crate::curation::review::{apply, list, Filters, ReviewChange, Reviewer};
    const LABEL: &str = "Certified answers withdrawn because their evidence changed";
    const LINK: &str = "/admin/reviews?kind=certification";
    database!(url);
    let f = Fixture::new(url).await;
    let id = f.certified_query().await;
    let pages = ["/admin/attention", "/admin"];
    for path in pages {
        assert!(!f.console(path, None, false, 200).await.contains(LABEL));
    }
    f.change("INSERT INTO source_retention(tenant_id,source_id,path,hold) SELECT tenant_id,source_id,filename,true FROM sources WHERE tenant_id=$1")
        .await;
    f.assert_removed(&id).await;
    let line =
        format!("<li><span class=\"badge warn\">1</span> <a href=\"{LINK}\">{LABEL}</a></li>");
    for path in pages {
        let page = f.console(path, None, false, 200).await;
        assert!(page.contains(&line), "{page}");
        // A reader and another tenant get neither the entry nor the count.
        assert!(!f.console(path, None, true, 200).await.contains(LABEL));
        let other = f.console_as("outside", path, None, false, 200).await;
        assert!(!other.contains(LABEL));
    }
    let item = format!("certification-{id}");
    assert!(f.console(LINK, None, false, 200).await.contains(&item));

    // The count follows the open items of the queue.
    let reviewer = Reviewer::operator(&f.tenant, "sam", None, false);
    for (head, action, decision, open) in [
        (0, "assign", None, 1),
        (1, "decide", Some("acknowledge"), 0),
        (2, "reopen", None, 1),
    ] {
        let change = ReviewChange {
            expected_head: head,
            action: action.into(),
            decision: decision.map(String::from),
            reason: None,
            superseding_claim: None,
            vocabulary_revision: None,
        };
        let key = format!("attention-{head}");
        let saved = apply(&f.state, &reviewer, &item, &key, change).await;
        assert!(saved.is_ok(), "{action}");
        let filters = Filters {
            kind: Some("certification".into()),
            ..Default::default()
        };
        let queue = list(&f.state, &reviewer, filters).await.ok().unwrap();
        assert_eq!(queue.items.len(), open, "{action}");
        let page = f.console(pages[0], None, false, 200).await;
        assert_eq!(page.contains(&line), open == 1, "{action}");
    }
}

#[tokio::test]
async fn complete_and_truncated_external_tables_always_require_a_fresh_answer() {
    use crate::certified::{Pins, Question};
    use munarium_core::hierarchy::{EvidenceBlock, TableBlock};
    database!(url);
    let f = Fixture::new(url).await;
    f.enable().await;
    let first = f.turn(&f.session("pat").await, "pat", QUESTION).await;
    let reply: munarium_api_types::CoveredTurnResponse = serde_json::from_value(first).unwrap();
    let access = munarium_access::AccessCtx::unrestricted("pat", &f.tenant);
    let collection = crate::governance_api::collection(&f.state, &f.tenant, "manuals")
        .await
        .unwrap();
    let q = Question::prepare(&f.state, &access, QUESTION, None, &[collection], None)
        .await
        .unwrap();
    assert!(Pins::turn(&q, &reply.turn, None, None).is_some());
    for truncated in [false, true] {
        for cell in ["supervisor", "director"] {
            let block = EvidenceBlock::CompleteTable(TableBlock {
                columns: vec!["approver".into()],
                rows: vec![vec![Some(cell.into())]],
                row_ids: vec!["1".into()],
                truncated,
                evidence_id: Some("register".into()),
            });
            let context = json!({"layer":"register","content":{"rows":[[cell]]}}).to_string();
            assert!(Pins::turn(
                &q,
                &reply.turn,
                Some(&[("register".into(), block)]),
                Some(&context)
            )
            .is_none());
        }
    }
}

// The outer request consumes one minute slot even on an early return.
// With two slots, the certified answer and one more request fit exactly.
#[tokio::test]
async fn reused_answers_consume_one_request_each() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    for turn in [false, true] {
        let f = Fixture::new(url.clone()).await;
        f.enable().await;
        let (path, request) = if turn {
            let original = f.session("pat").await;
            f.turn(&original, "pat", QUESTION).await;
            let next = f.session("jo").await;
            (
                format!("/v1/sessions/{next}/turns"),
                json!({"query":QUESTION,"complete":true}),
            )
        } else {
            f.query(QUESTION).await;
            (
                QUERY.to_owned(),
                json!({"question":QUESTION,"collections":["manuals"]}),
            )
        };
        let id = f.list().await["items"][0]["id"].clone();
        f.certify(&id, "lee", 200).await;
        f.state
            .quotas
            .configure(
                &f.state.config.auth,
                &crate::state::request_hash(b"reviewer"),
            )
            .unwrap();
        f.state.fleet.set_environment(&f.tenant);
        crate::replica_fleet::beat(&f.state).await.unwrap();
        crate::quota_tests::fresh_window(&f.state, 8).await;
        f.call(
            "PUT",
            "/v1/quotas",
            "reviewer",
            "lee",
            json!({"quota":"requests_per_minute","value":2,"revision":0}),
            200,
        )
        .await;
        let reused = f.call("POST", &path, "reader", "jo", request, 200).await;
        let mark = if turn {
            &reused["completion"]["certification"]
        } else {
            &reused["certification"]
        };
        assert_eq!(mark["id"], id);
        assert_eq!(f.count(), 1);
        f.call("GET", "/v1/limits", "reader", "jo", Value::Null, 200)
            .await;
        let denied = f
            .call("GET", "/v1/limits", "reader", "jo", Value::Null, 429)
            .await;
        assert_eq!(denied["quota"], "requests_per_minute");
    }
}

// A reuse may outlive its interaction row. It still belongs in the ranked
// report and must use the same database snapshot as all the other groups.
#[tokio::test]
async fn certified_usage_pages_preserve_the_opening_population() {
    database!(url);
    let f = Fixture::new(url).await;
    let id = f.certified_query().await;
    let add = async |session: &str| {
        sqlx::query(
            "INSERT INTO certified_answer_usage
            (tenant_id,answer_id,uid,session_id,collections,created_at)
            VALUES ($1,$2,'pat',$3,ARRAY['manuals'],clock_timestamp()-interval '1 hour')",
        )
        .bind(&f.tenant)
        .bind(id.as_i64())
        .bind(session)
        .execute(f.pool())
        .await
        .unwrap();
    };
    add("a").await;
    add("b").await;
    let path = "/v1/reports/usage?group_by=session&limit=1";
    let first = f
        .call("GET", path, "reviewer", "lee", Value::Null, 200)
        .await;
    assert_eq!(first["rows"][0]["key"], "a");
    assert_eq!(first["rows"][0]["certified_answers"], 1);
    let cursor = first["next_cursor"].as_str().expect("continuation");
    // Even a backdated insert must not change the next group or add a page.
    add("b").await;
    add("c").await;
    let page = f
        .call(
            "GET",
            &format!("{path}&cursor={cursor}"),
            "reviewer",
            "lee",
            Value::Null,
            200,
        )
        .await;
    assert_eq!(page["rows"][0]["key"], "b");
    assert_eq!(page["rows"][0]["certified_answers"], 1);
    assert_eq!(page["rows"][0]["interactions"], 0);
    assert!(page.get("next_cursor").is_none());
    let current = crate::reports_api::op_usage(&f.state, &f.tenant, "session", None, None)
        .await
        .unwrap();
    assert_eq!(current.len(), 3);
    assert_eq!(
        current
            .iter()
            .find(|row| row.key == "b")
            .unwrap()
            .certified_answers,
        Some(2)
    );
}

#[tokio::test]
async fn withdrawal_committed_while_reuse_waits_for_the_answer_wins() {
    database!(url);
    let f = Fixture::new(url).await;
    let id = f.certified_query().await;
    let mut owner = f.pool().begin().await.unwrap();
    let result =
        sqlx::query("UPDATE certified_answers SET state='withdrawn' WHERE tenant_id=$1 AND id=$2")
            .bind(&f.tenant)
            .bind(id.as_i64())
            .execute(&mut *owner)
            .await
            .unwrap();
    assert_eq!(result.rows_affected(), 1);
    let answer = concurrent_question(owner, f.query(QUESTION)).await;
    assert!(answer.get("certification").is_none());
    assert_eq!(answer["content"]["answer"], TEXT);
    assert_eq!(f.count(), 2);
}

#[tokio::test]
async fn concurrent_stale_reuses_retire_the_answer_once() {
    database!(url);
    let f = Fixture::new(url).await;
    let id = f.certified_query().await;
    // Change a pinned row version without running the active-index trigger.
    f.change("UPDATE index_versions SET manifest=manifest WHERE tenant_id=$1 AND active")
        .await;
    let (a, b) = tokio::join!(f.query(QUESTION), f.query(QUESTION));
    assert!(a.get("certification").is_none());
    assert!(b.get("certification").is_none());
    assert_eq!(f.count(), 3);
    f.assert_removed(&id).await;
}

#[tokio::test]
async fn withdrawal_joins_the_reader_queue_before_locking_the_row() {
    database!(url);
    let f = Fixture::new(url).await;
    let id = f.certified_query().await;
    let path = format!("{LIST}/{id}/withdraw");
    // Hold only a reader's queue position. The answer row itself is free.
    let mut reader = f.pool().begin().await.unwrap();
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(
           hashtextextended('certified-answer/' || tenant_id || '/' || id, 0))
         FROM certified_answers WHERE tenant_id=$1 AND id=$2",
    )
    .bind(&f.tenant)
    .bind(id.as_i64())
    .fetch_one(&mut *reader)
    .await
    .unwrap();
    let withdraw = |status| {
        f.call(
            "POST",
            &path,
            "reviewer",
            "lee",
            json!({"reason":"Recheck"}),
            status,
        )
    };
    withdraw(409).await;
    assert_eq!(f.query(QUESTION).await["certification"]["id"], id);
    reader.commit().await.unwrap();
    withdraw(200).await;
    assert!(f.query(QUESTION).await.get("certification").is_none());
    assert_eq!(f.count(), 2);
}

#[tokio::test]
async fn candidate_contents_stay_within_the_stored_size() {
    database!(url);
    let f = Fixture::new(url).await;
    f.enable().await;
    f.query(QUESTION).await;
    let id = f.list().await["items"][0]["id"].clone();
    // Leave 100 bytes, which a short reason fits and a long one exceeds.
    let most = munarium_limits::Limit::CertifiedBytes.max() as i64;
    let contents: Value =
        sqlx::query_scalar("SELECT contents FROM certified_answers WHERE tenant_id=$1 AND id=$2")
            .bind(&f.tenant)
            .bind(id.as_i64())
            .fetch_one(f.pool())
            .await
            .unwrap();
    let padding = most - 100 - contents.to_string().len() as i64;
    sqlx::query(
        "UPDATE certified_answers SET contents=jsonb_set(contents,'{question}',
            to_jsonb((contents->>'question') || repeat('x',$3::int))) WHERE tenant_id=$1 AND id=$2",
    )
    .bind(&f.tenant)
    .bind(id.as_i64())
    .bind(padding as i32)
    .execute(f.pool())
    .await
    .unwrap();
    let certify = |reason: String, status: u16| {
        let body = json!({"id": id, "reason": reason});
        f.call("POST", LIST, "reviewer", "lee", body, status)
    };
    certify("x".repeat(200), 400).await;
    assert_eq!(certify("x".repeat(50), 200).await["state"], "certified");
}
