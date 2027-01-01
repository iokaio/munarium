// SPDX-License-Identifier: Apache-2.0
//! Current collection permissions apply to all stored passages.
use super::*;
use munarium_proto::mmp::v1::{
    session_service_server::SessionService, CloseSessionRequest, GetSessionRequest,
};
use prost::Message;

const OWNER: &str = "history-owner";
fn elevated(f: &Fixture) -> String {
    munarium_access::issue(
        SECRET,
        OWNER,
        &f.tenant,
        2,
        vec!["blue".into()],
        vec!["mcp".into(), "query".into()],
        None,
        3600,
        format!("tok-{}", uuid::Uuid::new_v4().simple()),
    )
    .unwrap()
    .0
}

async fn record(f: &Fixture, reader: &str) -> String {
    let id = native_session(f, reader, OWNER, "handbook").await;
    let (status, body) = f
        .native(
            "POST",
            &format!("/v1/sessions/{id}/turns"),
            reader,
            OWNER,
            Some(json!({"query":"orchid","complete":true})),
        )
        .await;
    assert_eq!(status, 200);
    let turn: Value = serde_json::from_slice(&body).unwrap();
    assert!(turn["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["collection"] == "beta"));
    assert!(turn["completion"].get("multi_collection").is_none());
    assert!(turn["completion"].get("certification").is_none());
    id
}
async fn set_beta(f: &Fixture, level: i32, tags: &[&str], state: &str) {
    sqlx::query("UPDATE collections SET access_level=$3,compartments=$4,status=$5 WHERE tenant_id=$1 AND id=$2")
        .bind(&f.tenant).bind(&f.beta).bind(level).bind(tags).bind(state)
        .execute(f.a.pg_pool().unwrap()).await.unwrap();
}
fn request(id: &str, reader: &str, uid: &str) -> tonic::Request<GetSessionRequest> {
    let mut req = tonic::Request::new(GetSessionRequest {
        session_id: id.into(),
    });
    req.metadata_mut()
        .insert("authorization", format!("Bearer {reader}").parse().unwrap());
    req.metadata_mut()
        .insert("munarium-uid", uid.parse().unwrap());
    req
}
async fn stored(f: &Fixture, id: &str) -> (String, String) {
    sqlx::query_as("SELECT state,xmin::text FROM sessions WHERE tenant_id=$1 AND id=$2")
        .bind(&f.tenant)
        .bind(id)
        .fetch_one(f.a.pg_pool().unwrap())
        .await
        .unwrap()
}
async fn test_read(change: &str) {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let ordinary = f.reader(OWNER);
    let elevated = elevated(&f);
    let opening = if matches!(change, "lower" | "untag") {
        &elevated
    } else {
        &ordinary
    };
    match change {
        "lower" => set_beta(&f, 2, &[], "active").await,
        "untag" => set_beta(&f, 0, &["blue"], "active").await,
        _ => {}
    }
    let id = record(&f, opening).await;
    let path = format!("/v1/sessions/{id}");
    let pool = f.a.pg_pool().unwrap();
    if change == "envelope" || change == "empty" {
        sqlx::query("UPDATE session_turns SET hits=(SELECT jsonb_agg(h) FROM jsonb_array_elements(hits) h WHERE h->>'collection'<>'beta') WHERE tenant_id=$1 AND session_id=$2")
            .bind(&f.tenant).bind(&id).execute(pool).await.unwrap();
    }
    if change == "hits" || change == "empty" {
        sqlx::query("UPDATE session_turns SET envelope=(SELECT jsonb_agg(CASE WHEN e->>'collection'='beta'
            THEN jsonb_set(e,'{envelope}',jsonb_build_object('chunk_ids','[]'::jsonb,'source_ids','[]'::jsonb,
            'source_paths','[]'::jsonb,'source_content_hashes','[]'::jsonb,'index_version','1','event_watermark',0)) ELSE e END)
            FROM jsonb_array_elements(envelope) e) WHERE tenant_id=$1 AND session_id=$2")
            .bind(&f.tenant).bind(&id).execute(pool).await.unwrap();
    }
    let original = f.native("GET", &path, opening, OWNER, None).await;
    assert_eq!(original.0, 200);
    let service = crate::grpc_platform::SessionSvc { state: f.a.clone() };
    let original_rpc = service
        .get_session(request(&id, opening, OWNER))
        .await
        .unwrap()
        .into_inner()
        .encode_to_vec();
    let args = json!({"session_id":id});
    let original_page = tool(&f.ra, opening, "get_session", args.clone()).await;
    assert!(original_page["structuredContent"]["turns"].is_array());
    match change {
        "lower" | "untag" => {}
        "remove" => set_beta(&f, 0, &[], "removed").await,
        "compartment" => set_beta(&f, 0, &["new"], "active").await,
        _ => set_beta(&f, 3, &[], "active").await,
    }
    let rest = f.native("GET", &path, &ordinary, OWNER, None).await;
    let rpc = service.get_session(request(&id, &ordinary, OWNER)).await;
    let page = tool(&f.ra, &ordinary, "get_session", args.clone()).await;
    let ordinal = tool(
        &f.ra,
        &ordinary,
        "get_session",
        json!({"session_id":id,"ordinal":1}),
    )
    .await;
    let report = crate::mcp_tools::session_projection(
        &f.a,
        &crate::rest::data_plane_access(
            &f.a,
            &{
                let mut h = axum::http::HeaderMap::new();
                h.insert(
                    "authorization",
                    format!("Bearer {ordinary}").parse().unwrap(),
                );
                h
            },
            OWNER,
            "query",
        )
        .await
        .unwrap(),
        args.as_object().unwrap(),
    )
    .await;
    assert_eq!(f.native("GET", &path, RW, OWNER, None).await, original);
    assert_eq!(
        service
            .get_session(request(&id, RW, OWNER))
            .await
            .unwrap()
            .into_inner()
            .encode_to_vec(),
        original_rpc
    );
    if change == "empty" {
        assert_eq!(rest, original);
        assert_eq!(rpc.unwrap().into_inner().encode_to_vec(), original_rpc);
        assert_eq!(
            original_page["structuredContent"],
            page["structuredContent"]
        );
        assert!(report.is_ok());
        return;
    }
    let denied = [
        rest.0 == 403,
        rpc.as_ref()
            .is_err_and(|s| s.code() == tonic::Code::PermissionDenied),
        page["isError"] == true,
        ordinal["isError"] == true,
        report.is_err(),
    ];
    assert_eq!(
        denied, [true; 5],
        "{change}: REST, gRPC, MCP page, MCP ordinal, report"
    );
    let problem = String::from_utf8(rest.1).unwrap();
    assert!(problem.contains("session access required"));
    assert_eq!(problem_slug(&page), "forbidden");
    assert_eq!(problem_slug(&ordinal), "forbidden");
    for message in [
        problem,
        rpc.unwrap_err().message().into(),
        page.to_string(),
        ordinal.to_string(),
    ] {
        assert!(!message.contains("beta") && !message.contains("orchid"));
    }
    if !matches!(change, "lower" | "untag") {
        set_beta(&f, 0, &[], "active").await;
    }
    assert_eq!(f.native("GET", &path, opening, OWNER, None).await, original);
    assert_eq!(
        service
            .get_session(request(&id, opening, OWNER))
            .await
            .unwrap()
            .into_inner()
            .encode_to_vec(),
        original_rpc
    );
    assert_eq!(
        tool(&f.ra, opening, "get_session", args).await["structuredContent"],
        original_page["structuredContent"]
    );
}
#[tokio::test]
async fn lower_level() {
    test_read("lower").await;
}
#[tokio::test]
async fn lose_compartment() {
    test_read("untag").await;
}
#[tokio::test]
async fn removed_collection() {
    test_read("remove").await;
}
#[tokio::test]
async fn new_compartment() {
    test_read("compartment").await;
}
#[tokio::test]
async fn envelope_without_hit() {
    test_read("envelope").await;
}
#[tokio::test]
async fn hit_without_envelope() {
    test_read("hits").await;
}
#[tokio::test]
async fn empty_search() {
    test_read("empty").await;
}

async fn test_close(transport: &str) {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let owner = f.reader(OWNER);
    let id = record(&f, &owner).await;
    let path = format!("/v1/sessions/{id}");
    let original: Value =
        serde_json::from_slice(&f.native("GET", &path, &owner, OWNER, None).await.1).unwrap();
    let service = crate::grpc_platform::SessionSvc { state: f.a.clone() };
    let close = async |tok: &str, uid: &str| match transport {
        "rest" => {
            let (status, bytes) = f
                .native("POST", &format!("{path}/close"), tok, uid, None)
                .await;
            assert_eq!(status, 403);
            String::from_utf8(bytes).unwrap()
        }
        "grpc" => {
            let error = service
                .close_session(request(&id, tok, uid).map(|r| CloseSessionRequest {
                    session_id: r.session_id,
                }))
                .await
                .unwrap_err();
            assert_eq!(error.code(), tonic::Code::PermissionDenied);
            error.message().to_string()
        }
        _ => {
            let out = tool(
                &f.ra,
                tok,
                "close_session",
                json!({"session_id":id,"operation_key":fresh_key()}),
            )
            .await;
            assert_eq!(problem_slug(&out), "forbidden");
            out["content"].to_string()
        }
    };
    let before = stored(&f, &id).await;
    assert_eq!(before.0, "open");
    let other = f.reader("other");
    let wrong = close(&other, "other").await;
    assert!(!wrong.contains("beta"));
    assert_eq!(stored(&f, &id).await, before);
    set_beta(&f, 2, &[], "active").await;
    let denied = close(&owner, OWNER).await;
    assert!(!denied.contains("beta") && !denied.contains("orchid"));
    if transport != "mcp" {
        assert_eq!(
            wrong, denied,
            "the refusal must not identify the failed check"
        );
    }
    let after = stored(&f, &id).await;
    assert_eq!(after.0, "closed");
    assert_eq!(close(&owner, OWNER).await, denied);
    assert_eq!(stored(&f, &id).await, after);
    set_beta(&f, 0, &[], "active").await;
    let (status, body) = f.native("GET", &path, &owner, OWNER, None).await;
    assert_eq!(status, 200);
    let restored: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(restored["state"], "closed");
    assert_eq!(restored["turns"], original["turns"]);
}
#[tokio::test]
async fn close_rest() {
    test_close("rest").await;
}
#[tokio::test]
async fn close_grpc() {
    test_close("grpc").await;
}
#[tokio::test]
async fn close_mcp() {
    test_close("mcp").await;
}
