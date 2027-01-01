// SPDX-License-Identifier: Apache-2.0
//! A renewal may narrow a session's document search and cannot widen it.
use super::*;
use munarium_proto::mmp::v1::{session_service_server::SessionService, TurnRequest};

const OWNER: &str = "turn-owner";
const QUESTION: &str = "orchid archive";

async fn setup(tagged: bool) -> Option<(Fixture, String, String)> {
    let f = fixture(database()?, paid()).await;
    let pool = f.a.pg_pool().unwrap();
    let (level, tags) = if tagged {
        (0, vec!["blue"])
    } else {
        (2, vec![])
    };
    sqlx::query(
        "UPDATE collections SET access_level=$3,compartments=$4 WHERE tenant_id=$1 AND id=$2",
    )
    .bind(&f.tenant)
    .bind(&f.beta)
    .bind(level)
    .bind(&tags)
    .execute(pool)
    .await
    .unwrap();
    let opening = munarium_access::issue(
        SECRET,
        OWNER,
        &f.tenant,
        level,
        tags.into_iter().map(String::from).collect(),
        vec!["query".into(), "mcp".into()],
        None,
        3600,
        format!("tok-{}", uuid::Uuid::new_v4().simple()),
    )
    .unwrap()
    .0;
    let narrower = f.reader(OWNER);
    Some((f, opening, narrower))
}

async fn turn(f: &Fixture, id: &str, bearer: &str, body: Value) -> Value {
    let (status, bytes) = f
        .native(
            "POST",
            &format!("/v1/sessions/{id}/turns"),
            bearer,
            OWNER,
            Some(body),
        )
        .await;
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, 200, "{reply}");
    reply
}

fn only_alpha(reply: &Value, policy: &str) {
    assert_eq!(reply["collections_searched"], json!(["alpha"]));
    assert_eq!(reply["skipped"], json!([]));
    assert_eq!(
        reply["coverage"],
        json!({
            "policy":policy,"complete":true,"withheld_claims":[],
            "members":[{"collection":"alpha","stage":"search","outcome":"complete","hits":1}]
        })
    );
    assert!(!reply.to_string().contains("beta"));
}

async fn verify_narrower(tagged: bool, complete: bool, policy: &str) {
    let Some((f, opening, narrower)) = setup(tagged).await else {
        return;
    };
    let id = native_session(&f, &opening, OWNER, "handbook").await;
    let request = json!({"query":QUESTION,"complete":complete,"collection_availability":policy});
    let reply = turn(&f, &id, &narrower, request.clone()).await;
    assert_eq!(f.rec.arrivals.load(Ordering::SeqCst), usize::from(complete));
    if complete {
        let prompt = f.rec.last_prompt.lock().unwrap().clone();
        assert!(prompt.contains("evidence from alpha"));
        assert!(
            !prompt.contains("beta"),
            "a lost passage reached the provider"
        );
    }
    only_alpha(&reply, policy);
    let saved: Vec<String> = sqlx::query_scalar(
        "SELECT collections_searched FROM session_turns WHERE tenant_id=$1 AND session_id=$2",
    )
    .bind(&f.tenant)
    .bind(&id)
    .fetch_one(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(saved, ["alpha"]);

    let (status, bytes) = f
        .native(
            "POST",
            &format!("/v1/sessions/{id}/turns/stream"),
            &narrower,
            OWNER,
            Some(request.clone()),
        )
        .await;
    assert_eq!(status, 200);
    let wire = String::from_utf8(bytes).unwrap();
    assert!(
        wire.contains("event: progress") && wire.contains("event: done"),
        "{wire}"
    );
    assert!(!wire.contains("beta"));
    let mut request = tonic::Request::new(TurnRequest {
        session_id: id,
        query: QUESTION.into(),
        complete,
        collection_availability: policy.into(),
        ..Default::default()
    });
    request.metadata_mut().insert(
        "authorization",
        format!("Bearer {narrower}").parse().unwrap(),
    );
    request
        .metadata_mut()
        .insert("munarium-uid", OWNER.parse().unwrap());
    let typed = crate::grpc_platform::SessionSvc { state: f.a.clone() }
        .turn(request)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(typed.collections_searched, ["alpha"]);
    assert!(!format!("{typed:?}").contains("beta"));
    assert_eq!(
        f.rec.arrivals.load(Ordering::SeqCst),
        if complete { 3 } else { 0 }
    );
}

#[tokio::test]
async fn lower_level_with_completion() {
    verify_narrower(false, true, "require").await;
}

#[tokio::test]
async fn lost_compartment_without_completion() {
    verify_narrower(true, false, "report").await;
}

#[tokio::test]
async fn restored_access_and_static_reader_follow_the_opening_choice() {
    let Some((f, opening, narrower)) = setup(false).await else {
        return;
    };
    let id = native_session(&f, &opening, OWNER, "handbook").await;
    let body = json!({"query":QUESTION,"complete":true});
    let mut searches = Vec::new();
    for token in [opening.as_str(), &narrower, &opening, RW] {
        let reply = turn(&f, &id, token, body.clone()).await;
        searches.push(reply["collections_searched"].clone());
    }
    assert_eq!(
        json!(searches),
        json!([
            ["alpha", "beta"],
            ["alpha"],
            ["alpha", "beta"],
            ["alpha", "beta"]
        ])
    );
}

#[tokio::test]
async fn renewal_and_static_reader_cannot_expand_the_opening_clearance() {
    let Some((f, opening, narrower)) = setup(false).await else {
        return;
    };
    let body = json!({"query":QUESTION,"complete":true});
    let id = native_session(&f, &narrower, OWNER, "handbook").await;
    for token in [opening.as_str(), RW] {
        let reply = turn(&f, &id, token, body.clone()).await;
        assert_eq!(reply["collections_searched"], json!(["alpha"]));
        assert!(!f.rec.last_prompt.lock().unwrap().contains("beta"));
    }
}

#[tokio::test]
async fn no_remaining_collection_refuses_before_completion() {
    let Some((f, opening, narrower)) = setup(false).await else {
        return;
    };
    sqlx::query("UPDATE collections SET access_level=2 WHERE tenant_id=$1 AND id=$2")
        .bind(&f.tenant)
        .bind(&f.alpha)
        .execute(f.a.pg_pool().unwrap())
        .await
        .unwrap();
    let id = native_session(&f, &opening, OWNER, "handbook").await;
    for policy in ["require", "report"] {
        let (status, bytes) = f
            .native(
                "POST",
                &format!("/v1/sessions/{id}/turns"),
                &narrower,
                OWNER,
                Some(json!({"query":QUESTION,"complete":true,"collection_availability":policy})),
            )
            .await;
        assert_eq!(status, 403);
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(problem["detail"]
            .as_str()
            .unwrap()
            .contains("no collections in this runbook are visible at your access level"));
        assert!(!problem.to_string().contains("alpha") && !problem.to_string().contains("beta"));
    }
    assert_eq!(f.rec.arrivals.load(Ordering::SeqCst), 0);
    let turns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM session_turns WHERE tenant_id=$1 AND session_id=$2",
    )
    .bind(&f.tenant)
    .bind(&id)
    .fetch_one(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(turns, 0);
}

#[tokio::test]
async fn document_profile_uses_the_current_compartments() {
    let Some((f, opening, narrower)) = setup(true).await else {
        return;
    };
    let pool = f.a.pg_pool().unwrap();
    let yaml: String = sqlx::query_scalar(
        "SELECT yaml FROM runbooks WHERE tenant_id=$1 AND runbook_ref='handbook@1'",
    )
    .bind(&f.tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    let yaml = yaml.replace("name: handbook,", "name: research,").replace(
        "  models:",
        r#"  retrieval:
    researchProfiles:
      - name: archive
        layers:
          - { name: documents, sources: [alpha, beta], role: primary }
  models:"#,
    );
    sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) VALUES ($1,'research@1',$2)")
        .bind(&f.tenant)
        .bind(yaml)
        .execute(pool)
        .await
        .unwrap();
    let id = native_session(&f, &opening, OWNER, "research").await;
    let reply = turn(
        &f,
        &id,
        &narrower,
        json!({"query":QUESTION,"research_profile":"archive","complete":true}),
    )
    .await;
    assert_eq!(reply["collections_searched"], json!(["alpha"]));
    assert!(!reply.to_string().contains("beta"));
    let prompt = f.rec.last_prompt.lock().unwrap();
    assert!(prompt.contains("evidence from alpha") && !prompt.contains("beta"));
}

async fn missing_index(policy: &str) {
    let Some((f, opening, narrower)) = setup(false).await else {
        return;
    };
    let id = native_session(&f, &opening, OWNER, "handbook").await;
    let changed = sqlx::query(
        "UPDATE index_versions SET active=false, deactivated_at=now()
          WHERE tenant_id=$1 AND collection_id=$2 AND active",
    )
    .bind(&f.tenant)
    .bind(&f.beta)
    .execute(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    let request = json!({"query":QUESTION,"complete":true,"collection_availability":policy});
    let (status, bytes) = f
        .native(
            "POST",
            &format!("/v1/sessions/{id}/turns/stream"),
            &narrower,
            OWNER,
            Some(request),
        )
        .await;
    assert_eq!(status, 200);
    let wire = String::from_utf8(bytes).unwrap();
    assert!(!wire.contains("beta"));
    let done = wire
        .split("\n\n")
        .find(|frame| frame.contains("event: done"))
        .unwrap();
    let data = done
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    only_alpha(&serde_json::from_str(data).unwrap(), policy);
    assert!(!f
        .rec
        .last_prompt
        .lock()
        .unwrap()
        .contains("coverage notice"));
}

#[tokio::test]
async fn strict_ignores_a_lost_member_without_an_index() {
    missing_index("require").await;
}

#[tokio::test]
async fn report_omits_a_lost_member_without_an_index() {
    missing_index("report").await;
}

/// Narrowing an ordinary search does not authorize a report that needs
/// the entire opening clearance, even when alpha is still readable.
#[tokio::test]
async fn reports_still_require_the_opening_clearance() {
    let Some((f, opening, narrower)) = setup(false).await else {
        return;
    };
    let pool = f.a.pg_pool().unwrap();
    let template: String = sqlx::query_scalar(
        "SELECT yaml FROM runbooks WHERE tenant_id=$1 AND runbook_ref='handbook@1'",
    )
    .bind(&f.tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    for (name, option) in [
        ("compare", "multiCollection: true"),
        ("support", "statementSupport: disclose"),
    ] {
        let yaml = template
            .replace("name: handbook,", &format!("name: {name},"))
            .replace("promptTemplate:", &format!("{option}, promptTemplate:"));
        sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) VALUES ($1,$2,$3)")
            .bind(&f.tenant)
            .bind(format!("{name}@1"))
            .bind(yaml)
            .execute(pool)
            .await
            .unwrap();
        let id = native_session(&f, &opening, OWNER, name).await;
        let (status, bytes) = f
            .native(
                "POST",
                &format!("/v1/sessions/{id}/turns"),
                &narrower,
                OWNER,
                Some(json!({"query":QUESTION,"complete":true})),
            )
            .await;
        assert_eq!(status, 403, "{name}");
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(problem["detail"]
            .as_str()
            .unwrap()
            .contains("session access required"));
        assert!(!problem.to_string().contains("beta"));
    }
    assert_eq!(f.rec.arrivals.load(Ordering::SeqCst), 0);
}
