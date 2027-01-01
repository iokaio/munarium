// SPDX-License-Identifier: Apache-2.0
//! Exercise the real MCP entry and PostgreSQL, with an in-process gRPC worker.
use super::*;
#[path = "mcp_compute_authority_tests.rs"]
mod authority_tests;
#[path = "mcp_compute_large_tests.rs"]
mod large_tests;
#[path = "mcp_compute_pages.rs"]
mod pages;
#[path = "mcp_compute_races.rs"]
mod races;
#[path = "mcp_compute_connect.rs"]
mod reconnect;
#[path = "mcp_compute_worker_tests.rs"]
mod worker_tests;
use crate::mcp_compute::Connection;
use base64::Engine as _;
use munarium_compute_wire::{
    fake::FakeWorker,
    v2::{done::Outcome, Done},
};
use sha2::{Digest, Sha256};

const CSV_BYTES:&str="\"dome\",\"state\"\n\"west\",\"queued\"\n\"east\",\"queued\"\n\"west\",\"ready\"\n\"west\",\"done\"\n";
const PROGRAM: &str = r#"(rows) => {
  const counts = {};
  for (const r of rows) {
    if (r.state === "queued" || r.state === "ready") {
      counts[r.dome] = (counts[r.dome] ?? 0) + 1;
    }
  }
  return counts;
}"#;
const HASH: &str = "sha256:aafbc5cfa050a10f80bc3fd1ffafb96c475486ede71c4fd2c877b66b413bb2af";
const TENANT: &str = "observatory";
const ROUTE: &str = "/mcp/evidence";
fn worker() -> FakeWorker {
    let mut fake = FakeWorker::default();
    fake.done = Some(Done {
        dates: Vec::new(),
        outcome: Some(Outcome::CanonicalJson(br#"{"east":1,"west":2}"#.to_vec())),
        fuel_used: 123,
        peak_memory_bytes: 456,
        rows_read: 4,
        run_micros: 987,
        total_micros: 1234,
        worker_sha256: fake.description.worker_sha256.clone(),
    });
    fake
}
struct Example {
    app: Arc<AppState>,
    router: axum::Router,
    token: String,
    id: String,
}

async fn example(url: &str, fake: &FakeWorker, edit: impl FnOnce(&mut McpSettings)) -> Example {
    example_pool(url, fake, 1, edit).await
}

async fn example_pool(
    url: &str,
    fake: &FakeWorker,
    connections: u32,
    edit: impl FnOnce(&mut McpSettings),
) -> Example {
    let mut cfg = config(Some(url.into()), TENANT, "code-mode");
    let der =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    cfg.token_keys = munarium_access::CapabilityKeys::parse(
        &json!({"signing":{"kid":"example",
        "key":base64::engine::general_purpose::STANDARD.encode(der.as_ref())}})
        .to_string(),
    )
    .unwrap();
    cfg.token_revocation_check = false;
    cfg.db_max_conns = connections;
    cfg.source_store = SourceStoreConfig::Pg;
    cfg.instance_id = format!("code-{}", uuid::Uuid::new_v4().simple());
    let mut settings = McpSettings {
        tool_sets_enabled: true,
        compute: Some(Connection::fixture(fake.channel())),
        ..enabled()
    };
    edit(&mut settings);
    let app = AppState::new_with_mcp(cfg, settings).await.unwrap();
    app.fleet.set_environment(TENANT);
    crate::replica_fleet::beat(&app).await.unwrap();
    if app.mcp.settings.tool_sets_file.is_none() {
        crate::mcp_tool_sets::set_builtin_enabled(
            &app,
            TENANT,
            "evidence",
            true,
            "ops",
            Some("open"),
        )
        .await
        .unwrap();
        crate::mcp_compute_switch::set_for_test(&app, TENANT, true).await;
    }
    let token = token_with_sets(
        TENANT,
        "reader",
        &["mcp", "evidence_read", "evidence_code"],
        Some(&["evidence", "lab"]),
    );
    let access: munarium_access::AccessCtx =
        munarium_access::verify(SECRET, &token).unwrap().into();
    sqlx::query("INSERT INTO access_tokens (tenant_id,jti,uid,access_level,scopes,issued_by,expires_at)
        VALUES ($1,$2,'reader',0,'{mcp,evidence_read,evidence_code}','broker',now()+interval '1 hour')")
        .bind(TENANT).bind(&access.jti).execute(app.pg_pool().unwrap()).await.unwrap();
    let router = crate::rest::router(app.clone());
    let id = seal_csv(&app, &token, CSV_BYTES, ["dome", "state"], 4).await;
    Example {
        app,
        router,
        token,
        id,
    }
}

async fn seal_csv(app: &AppState, token: &str, csv: &str, names: [&str; 2], rows: i64) -> String {
    let access = munarium_access::verify(SECRET, token).unwrap().into();
    let hash = format!("sha256:{}", hex::encode(Sha256::digest(csv.as_bytes())));
    let manifest = json!({
        "contract_version":munarium_core::evidence::CONTRACT_VERSION.trim(),
        "canon":"canon@1","tenant":TENANT,"kind":"table","logical_result_hash":hash,
        "artifact_hash":hash,"bytes_len":csv.len(),"media_type":munarium_core::evidence::MEDIA_TYPE_CSV,
        "source":{"source_id":"fiction","source_version":1,"adapter":"postgres"},
        "versions":{"policy":"policy@1"},
        "schema":{"columns":[{"id":"c1","name":names[0],"type":"string","nullable":false,"key":true},
                           {"id":"c2","name":names[1],"type":"string","nullable":true}]},
        "identity":{"row_id_rule":"keys","rows":rows},"completeness":{"truncated":false},
        "snapshot_vector":[{"source_id":"fiction","replay_level":"sealed_result"}],
        "execution":{"started_at":"2026-11-20T10:00:00Z","ended_at":"2026-11-20T10:00:01Z"},
        "authorization_class":{"access_level":0,"compartments":[]}
    });
    let bytes = base64::engine::general_purpose::STANDARD.encode(csv);
    crate::evidence_api::op_seal(app, &access, &manifest, Some(&bytes))
        .await
        .unwrap()
        .evidence_id
}

impl Example {
    async fn lab(&self) -> Value {
        let r = rpc_on(
            &self.router,
            "/mcp/lab",
            &self.token,
            "tools/call",
            json!({"name":"compute_evidence","arguments":self.arguments()}),
        )
        .await;
        assert_eq!(r.status, 200);
        r.body["result"].clone()
    }
    fn signed_issuance(&self, id: &str) -> String {
        let mut claims = munarium_access::verify(SECRET, &self.token).unwrap();
        claims.jti = id.into();
        self.app.config.token_keys.sign(&claims).unwrap()
    }
    fn pool(&self) -> &sqlx::PgPool {
        self.app.pg_pool().unwrap()
    }
    fn arguments(&self) -> Value {
        json!({"mode":"run","evidence_id":self.id,"artifact_hash":HASH,"program":PROGRAM})
    }
    async fn rpc(&self, revision: Revision, method: &str, params: Value) -> Value {
        self.response(revision, method, params).await.body["result"].clone()
    }
    async fn response(&self, revision: Revision, method: &str, params: Value) -> Reply {
        let r = match revision {
            Revision::Modern => rpc_on(&self.router, ROUTE, &self.token, method, params).await,
            Revision::Legacy => {
                let mut headers = JSON_HEADERS.to_vec();
                headers.push(("mcp-protocol-version", LEGACY));
                send_at(
                    &self.router,
                    ROUTE,
                    "POST",
                    Some(&self.token),
                    &headers,
                    serde_json::to_vec(
                        &json!({"jsonrpc":"2.0","id":"l","method":method,"params":params}),
                    )
                    .unwrap(),
                )
                .await
            }
        };
        assert_eq!(r.status, 200);
        assert!(r.body.get("result").is_some(), "missing RPC result");
        r
    }
    async fn call(&self, revision: Revision, args: Value) -> Value {
        self.rpc(
            revision,
            "tools/call",
            json!({"name":"compute_evidence","arguments":args}),
        )
        .await
    }
    async fn run(&self) -> Value {
        self.call(Revision::Modern, self.arguments()).await
    }
    async fn revoke(&self) {
        let access: munarium_access::AccessCtx =
            munarium_access::verify(SECRET, &self.token).unwrap().into();
        sqlx::query("INSERT INTO access_tokens (tenant_id,jti,uid,access_level,scopes,issued_by,expires_at,revoked_at)
            VALUES ($1,$2,'reader',0,'{mcp,evidence_read,evidence_code}','broker',now()+interval '1 hour',now())
            ON CONFLICT (tenant_id,jti) DO UPDATE SET revoked_at=now()")
            .bind(TENANT).bind(&access.jti).execute(self.pool()).await.unwrap();
        // Negative control. The ordinary helper opts out for this token.
        self.app.check_revocation(&access).await.unwrap();
    }
}

#[tokio::test]
async fn compute_describe_both_revisions_and_revocation_with_general_check_off() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |s| s.execution = Execution::RecoveryOnly).await;
    let args = json!({"mode":"describe","evidence_id":f.id});
    for revision in [Revision::Legacy, Revision::Modern] {
        let listing = f.rpc(revision, "tools/list", json!({})).await;
        let tool = &listing["tools"][1];
        assert_eq!(
            tool["outputSchema"],
            crate::mcp_compute::output_schema(&f.app.mcp.settings)
        );
        let result = f.call(revision, args.clone()).await;
        assert_eq!(result["_meta"]["io.munarium/result"], "projection");
        let d = &result["structuredContent"];
        assert_eq!(d["computable"], true);
        assert_eq!(d["artifact_hash"], HASH);
        assert_eq!(d["rows"], 4);
        assert!(d.get("derived").is_none());
        assert_eq!(
            problem_slug(&f.call(revision, f.arguments()).await),
            "mcp-tool-unavailable"
        );
    }
    f.revoke().await;
    assert_eq!(
        problem_slug(&f.call(Revision::Modern, args).await),
        "token-revoked"
    );
    assert_eq!(fake.table_bytes(), 0);
    let rows:i64=sqlx::query_scalar("SELECT count(*) FROM evidence_access a JOIN mcp_invocations i
        ON a.mcp_invocation_id=i.invocation_id WHERE a.tenant_id=$1 AND a.kind='manifest' AND i.form='compute_describe'")
        .bind(TENANT).fetch_one(f.pool()).await.unwrap();
    assert_eq!(rows, 2);
}

#[tokio::test]
async fn compute_worked_example_both_revisions() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    assert_eq!(
        crate::mcp_compute::worker_version(&f.app).await,
        Some(format!("sha256:{}", "07".repeat(32)))
    );
    for revision in [Revision::Legacy, Revision::Modern] {
        let r = f.call(revision, f.arguments()).await;
        assert_eq!(r["_meta"]["io.munarium/result"], "derived");
        let v = &r["structuredContent"];
        assert_eq!(v["result"], json!({"east":1,"west":2}));
        assert_eq!(v["derived"], true);
        assert_eq!(v["rows"], 4);
        assert_eq!(v["artifact_hash"], HASH);
        assert_eq!(
            v["program_sha256"],
            "sha256:60cd22e058d3d4824fea2f9608807111ccd8b2bc2a315f8e8bc7794bd05e1f42"
        );
        assert_eq!(
            v["result_sha256"],
            "sha256:9ac0f744d6c1fa30f0f12cf395a0c9dd6be5ef4f2c0b6ab4b6189e689fccd336"
        );
        assert_eq!(v["worker"], format!("sha256:{}", "07".repeat(32)));
        let ok:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM mcp_compute_completions c
            JOIN mcp_compute_programs p USING(invocation_id) JOIN mcp_invocations i USING(invocation_id)
            JOIN evidence_access a ON a.mcp_invocation_id=c.invocation_id WHERE c.invocation_id=$1 AND c.outcome='completed'
            AND a.kind='compute' AND i.form='compute_run' AND c.artifact_hash=$2 AND c.program_sha256=$3
            AND c.result_sha256=$4 AND c.fuel_used=123 AND c.rows_read=4 AND p.program=$5)")
            .bind(v["invocation_id"].as_str().unwrap()).bind(HASH).bind(v["program_sha256"].as_str().unwrap())
            .bind(v["result_sha256"].as_str().unwrap()).bind(PROGRAM.as_bytes()).fetch_one(f.pool()).await.unwrap();
        assert!(ok);
    }
    assert_eq!(fake.table_bytes(), 2 * CSV_BYTES.len() as u64);
}
