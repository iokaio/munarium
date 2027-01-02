// SPDX-License-Identifier: Apache-2.0
use super::*;

struct Client {
    f: Fixture,
    app: String,
    token: String,
    access: AccessCtx,
}

impl Client {
    async fn issued(url: String, delegated: bool) -> Self {
        let f = Fixture::configured(url, true).await;
        f.enable().await;
        let expires = chrono::Utc::now().timestamp() + 3600;
        let mut registration = json!({"action":"register","operation_id":"create","registration":{
              "name":"manuals","owner":"purchasing","scopes":["query"],"access_level":1,
              "compartments":["blue"],"runbooks":["buy"],"max_ttl_secs":300,"expires_at":expires}});
        if delegated {
            registration["registration"]["grant_kind"] = json!("service");
        }
        let app = f
            .call(
                "POST",
                "/v1/applications",
                "reviewer",
                "manager",
                registration,
                200,
            )
            .await["application_id"]
            .as_str()
            .unwrap()
            .to_string();
        let secret=f.call("POST","/v1/applications","reviewer","manager",json!({
            "action":"issue_key","application_id":app,"operation_id":"issue","expires_at":expires-60}),200).await;
        let mut request = json!({"tenant":f.tenant,"application_id":app,"operation_id":"exchange",
            "scopes":["query"],"access_level":1,"compartments":["blue"],"runbooks":["buy"],"ttl_secs":120});
        if delegated {
            let policy = json!([{"tenant":f.tenant,"revision":1,"rules":[{
                "id":"orders","application_id":app,"purpose":"report","scopes":["query"],"access_level":1,
                "compartments":["blue"],"runbooks":["buy"],"max_ttl_secs":120,
                "principal":{"kind":"service","service_id":"orders-report","owner":"purchasing","review_at":expires,"suspended":false}
            }]}]);
            let rules = crate::applications::Policies::parse(
                &policy.to_string(),
                &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
            )
            .unwrap();
            rules.activate(f.pool()).await.unwrap();
            assert!(f.state.grant_policies.set(rules).is_ok());
            request["grant"] = json!({"rule_id":"orders","purpose":"report"});
        }
        let issued = f
            .call(
                "POST",
                "/v1/application-tokens",
                secret["key"].as_str().unwrap(),
                "operator",
                request,
                200,
            )
            .await;
        let token = issued["token"].as_str().unwrap().to_owned();
        let access = f
            .access_for(&token, issued["uid"].as_str().unwrap_or(&app))
            .await;
        assert_eq!(access.jti, issued["jti"]);
        Self {
            f,
            app,
            token,
            access,
        }
    }
    async fn query(&self) -> Value {
        self.f
            .call(
                "POST",
                QUERY,
                &self.token,
                &self.access.uid,
                json!({"collections":["manuals"],"question":QUESTION}),
                200,
            )
            .await
    }
    async fn approve(&self) -> Value {
        let rows = self.f.list().await;
        let item = rows["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["state"] == "candidate")
            .expect("candidate");
        self.f.certify(&item["id"], "lee", 200).await;
        item["id"].clone()
    }
}

async fn application_history(url: String, delegated: bool) {
    let client = Client::issued(url, delegated).await;
    let f = &client.f;
    let access = &client.access;
    let subject = if delegated {
        "orders-report"
    } else {
        client.app.as_str()
    };
    let ordinary = client.query().await;
    let id = client.approve().await;
    let hit = client.query().await;
    assert_eq!(hit["certification"]["id"], id);
    assert_eq!(hit["content"], ordinary["content"]);
    assert_eq!(f.count(), 1);
    let (original, _) = f.first(&client.token, &access.uid, false).await;
    let id = client.approve().await;
    let (copy, turn) = f.first(&client.token, &access.uid, false).await;
    assert_eq!(turn["completion"]["certification"]["id"], id);
    assert_eq!(f.count(), 2);
    for sid in [original, copy] {
        let recorded:Option<String>=sqlx::query_scalar("SELECT application_jti FROM session_turns WHERE tenant_id=$1 AND session_id=$2 AND ordinal=1")
            .bind(&f.tenant).bind(&sid).fetch_one(f.pool()).await.unwrap();
        assert_eq!(recorded.as_ref(), Some(&access.jti));
        let trace = f
            .call(
                "GET",
                &format!("/v1/audit/sessions/{sid}/turns/1"),
                "reviewer",
                "manager",
                Value::Null,
                200,
            )
            .await;
        assert_eq!(trace["application_id"], client.app);
        assert_eq!(trace["subject"], subject);
        if delegated {
            assert_eq!(trace["principal_type"], "service");
            assert_eq!(trace["purpose"], "report");
            assert_eq!(trace["policy_revision"], 1);
        }
    }
    tokio::time::timeout(Duration::from_secs(5),async{
        loop {
            let linked:i64=sqlx::query_scalar("SELECT count(*) FROM interactions WHERE tenant_id=$1 AND token_jti=$2
                AND application_id=$3 AND grant_subject=$4 AND route_template='POST /v1.2/query' AND status=200")
                .bind(&f.tenant).bind(&access.jti).bind(&client.app).bind(subject).fetch_one(f.pool()).await.unwrap();
            if linked==2 {break;}
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("both query interactions linked to their issuance");
}

#[tokio::test]
async fn application_query_turn_and_audit() {
    database!(url);
    application_history(url, false).await;
}

#[tokio::test]
async fn delegated_query_turn_and_audit() {
    database!(url);
    application_history(url, true).await;
}

#[tokio::test]
async fn delegated_authority_is_checked_again_after_admission() {
    use crate::certified::Question;
    database!(url);
    for change in [
        "UPDATE application_grant_policies SET revision=revision+1 WHERE tenant_id=$1",
        "UPDATE application_registrations SET revision=revision+1 WHERE tenant_id=$1",
        "UPDATE access_tokens SET revoked_at=clock_timestamp() WHERE tenant_id=$1",
    ] {
        let client = Client::issued(url.clone(), true).await;
        let f = &client.f;
        client.query().await;
        let id = client.approve().await;
        let access = &client.access;
        let collection = crate::governance_api::collection(&f.state, &f.tenant, "manuals")
            .await
            .unwrap();
        let request = Question::prepare(&f.state, access, QUESTION, None, &[collection], None)
            .await
            .unwrap();
        assert!(request.reuse(&f.state, access).await.unwrap().is_some());
        f.change(change).await;
        assert!(request.reuse(&f.state, access).await.is_err(), "{change}");
        assert!(crate::applications::check_live(&f.state, access)
            .await
            .is_err());
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM certified_answer_usage WHERE tenant_id=$1 AND answer_id=$2",
        )
        .bind(&f.tenant)
        .bind(id.as_i64())
        .fetch_one(f.pool())
        .await
        .unwrap();
        assert_eq!(n, 1);
    }
}

// The caller passed normal authentication and entered the reuse transaction.
// Change policy while that transaction is waiting for the exact review row.
// A non-locking repeatable read would still see the earlier policy revision.
async fn policy_change_during_request(url: String, turn: bool) {
    let client = Client::issued(url, true).await;
    let f = &client.f;
    let uid = &client.access.uid;
    let token = &client.token;
    let (path, body) = if turn {
        f.first(token, uid, false).await;
        let session = f
            .call(
                "POST",
                "/v1/runbooks/buy/sessions",
                token,
                uid,
                Value::Null,
                200,
            )
            .await;
        (
            format!(
                "/v1/sessions/{}/turns",
                session["session_id"].as_str().unwrap()
            ),
            json!({"query":QUESTION,"complete":true}),
        )
    } else {
        client.query().await;
        (
            QUERY.to_string(),
            json!({"question":QUESTION,"collections":["manuals"]}),
        )
    };
    let id = client.approve().await;
    let mut owner = f.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM certified_answers WHERE tenant_id=$1 AND id=$2 FOR UPDATE")
        .bind(&f.tenant)
        .bind(id.as_i64())
        .fetch_one(&mut *owner)
        .await
        .unwrap();
    let edit = async {
        wait_for_certified_request(&mut owner, 5).await;
        sqlx::query("UPDATE application_grant_policies SET revision=revision+1 WHERE tenant_id=$1")
            .bind(&f.tenant)
            .execute(&mut *owner)
            .await
            .unwrap();
        owner.commit().await.unwrap();
    };
    let (_, reply) = tokio::join!(biased; edit, f.call("POST", &path, token, uid, body, 403));
    assert!(!reply.to_string().contains(TEXT));
    assert!(!reply.to_string().contains("certification"));
    assert_eq!(f.count(), 1);
    let usage: i64 =
        sqlx::query_scalar("SELECT count(*) FROM certified_answer_usage WHERE tenant_id=$1")
            .bind(&f.tenant)
            .fetch_one(f.pool())
            .await
            .unwrap();
    assert_eq!(usage, 0);
}
#[tokio::test]
async fn grant_change_during_query() {
    database!(url);
    policy_change_during_request(url, false).await;
}
#[tokio::test]
async fn grant_change_during_turn() {
    database!(url);
    policy_change_during_request(url, true).await;
}

// Hold both readers at the last statement before commit. The shared advisory
// locks mark arrivals in this private database. Polling a separate gate keeps
// the test independent of the 250 ms timeout on actual row lock waits.
#[tokio::test]
async fn concurrent_reuses_hold_answer_evidence_and_access_until_commit() {
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let client = Client::issued(url, true).await;
    let f = &client.f;
    client.query().await;
    let id = client.approve().await;
    sqlx::raw_sql(
        "CREATE FUNCTION pause_usage() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE deadline timestamptz := clock_timestamp() + interval '30 seconds';
         BEGIN
           IF current_setting('idle_in_transaction_session_timeout')::interval <= interval '0' THEN
             RAISE EXCEPTION 'a disconnected reader could hold the queue indefinitely';
           END IF;
           PERFORM pg_advisory_xact_lock_shared(NEW.answer_id);
           WHILE NOT pg_try_advisory_xact_lock_shared(-NEW.answer_id) LOOP
             IF clock_timestamp() >= deadline THEN
               RAISE EXCEPTION 'usage gate was never released';
             END IF;
             PERFORM pg_sleep(0.005);
           END LOOP;
           RETURN NEW;
         END $$;
         CREATE TRIGGER pause_usage AFTER INSERT ON certified_answer_usage
         FOR EACH ROW EXECUTE FUNCTION pause_usage()",
    )
    .execute(f.pool())
    .await
    .unwrap();
    let mut owner = f.pool().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(-id.as_i64().unwrap())
        .execute(&mut *owner)
        .await
        .unwrap();
    let observe = async {
        sqlx::raw_sql(
            "DO $$
             DECLARE deadline timestamptz := clock_timestamp() + interval '30 seconds';
                     target text;
             BEGIN
               LOOP
                 EXIT WHEN 2 = (SELECT count(DISTINCT pid) FROM pg_locks
                   WHERE locktype='advisory' AND granted AND mode='ShareLock'
                     AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
                     AND classid=0 AND objsubid=1
                     AND objid::bigint=(SELECT id FROM certified_answers WHERE state='certified'));
                 IF clock_timestamp() >= deadline THEN
                   RAISE EXCEPTION 'two reuses did not reach usage together';
                 END IF;
                 PERFORM pg_sleep(0.005);
               END LOOP;
               IF (SELECT pg_try_advisory_xact_lock(
                     hashtextextended('certified-answer/' || tenant_id || '/' || id, 0))
                   FROM certified_answers WHERE state='certified') THEN
                 RAISE EXCEPTION 'readers did not join the withdrawal queue';
               END IF;
               FOREACH target IN ARRAY ARRAY['certified_answers','sources','collections',
                   'access_tokens','application_registrations','application_grant_policies']
               LOOP
                 BEGIN
                   EXECUTE format('SELECT FROM %I FOR UPDATE NOWAIT', target);
                   RAISE EXCEPTION '% could change after the final check', target;
                 EXCEPTION WHEN lock_not_available THEN NULL; END;
               END LOOP;
             END $$",
        )
        .execute(&mut *owner)
        .await
        .unwrap();
        owner.commit().await.unwrap();
    };
    let (_, a, b) = tokio::join!(biased; observe, client.query(), client.query());
    assert_eq!(a["certification"]["id"], id);
    assert_eq!(b["certification"]["id"], id);
    assert_eq!(f.count(), 1);
    let uses: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM certified_answer_usage WHERE tenant_id=$1 AND answer_id=$2",
    )
    .bind(&f.tenant)
    .bind(id.as_i64())
    .fetch_one(f.pool())
    .await
    .unwrap();
    assert_eq!(uses, 2);
}
