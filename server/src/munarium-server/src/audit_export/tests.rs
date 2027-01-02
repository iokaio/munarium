// SPDX-License-Identifier: Apache-2.0
use super::*;
mod syslog;
use crate::lifecycle::tests::listeners;
use serde_json::json;
use sqlx::{Connection, PgConnection, PgPool};

async fn database() -> Option<PgPool> {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").ok()?;
    let pool = PgPool::connect(&url).await.unwrap();
    sqlx::migrate!("../munarium-store-pg/migrations")
        .run(&pool)
        .await
        .unwrap();
    let schema = format!("audit_test_{}", unique());
    // Isolate the cursor and the destination registry from other test writers.
    sqlx::raw_sql(&format!(
        "CREATE SCHEMA {schema};
        CREATE TABLE {schema}.interactions (LIKE interactions INCLUDING ALL);
        CREATE TABLE {schema}.console_actions (LIKE console_actions INCLUDING ALL);
        CREATE TABLE {schema}.console_sessions (LIKE console_sessions INCLUDING ALL);
        ALTER TABLE {schema}.console_sessions DROP COLUMN approval_inputs;
        CREATE TABLE {schema}.console_oidc_actions (LIKE console_oidc_actions INCLUDING ALL);
        CREATE TABLE {schema}.mcp_invocations (LIKE mcp_invocations INCLUDING ALL);
        CREATE TABLE {schema}.audit_trace_reads (LIKE audit_trace_reads INCLUDING ALL);
        CREATE TABLE {schema}.interaction_retirements (LIKE interaction_retirements INCLUDING ALL);"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let options = (*pool.connect_options())
        .clone()
        .options([("search_path", schema.as_str())]);
    let isolated = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options)
        .await
        .unwrap();
    sqlx::raw_sql(concat!(
        include_str!("../../../munarium-store-pg/migrations/0119_audit_export.sql"),
        "\n",
        include_str!("../../../munarium-store-pg/migrations/0124_console_approvals.sql")
    ))
    .execute(&isolated)
    .await
    .unwrap();
    Some(isolated)
}

async fn cleanup(pool: PgPool) {
    let schema: String = sqlx::query_scalar("SELECT current_schema()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        schema.starts_with("audit_test_")
            && schema.len() == 43
            && schema[11..].bytes().all(|b| b.is_ascii_hexdigit())
    );
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

// Other PostgreSQL suites can have earlier writers open in this database.
// Wait for their horizons without weakening any cursor assertion.
async fn eligible(pool: &PgPool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let ready: bool = sqlx::query_scalar(
                "SELECT pg_snapshot_xmin(pg_current_snapshot())::text::bigint
                > coalesce(max(writer),0) FROM audit_export_events",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("open transaction still holds the test horizon");
}

async fn enable(pool: &PgPool) {
    sqlx::query("INSERT INTO audit_export_registrations(name,definition) VALUES ('test','test')")
        .execute(pool)
        .await
        .unwrap();
}

fn unique() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

async fn insert(c: &mut PgConnection, tenant: &str, status: i32) {
    sqlx::query(
        "INSERT INTO interactions
        (tenant_id,id,uid,method,plane,status,route_template,request,response,
         session_id,request_id,runbook_ref,collection_ids,token_jti,instance_id,
         application_id,grant_subject)
        VALUES ($1,$2,'marker','GET /marker','rest',$3,'GET /v1/collections',
         '\"marker\"','\"marker\"','marker','marker','marker','{marker}','marker','marker',
         'application-marker','subject-marker')",
    )
    .bind(tenant)
    .bind(unique())
    .bind(status)
    .execute(c)
    .await
    .unwrap();
}

#[tokio::test]
async fn snapshot_horizon_excludes_open_writers_but_not_the_completed_prefix() {
    let Some(pool) = database().await else { return };
    enable(&pool).await;
    let t = unique();
    let mut other = pool.acquire().await.unwrap();
    insert(&mut other, &t, 200).await;
    eligible(&pool).await;
    let mut first = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut *first)
        .await
        .unwrap();
    insert(&mut other, &t, 201).await;
    let mut nested = first.begin().await.unwrap();
    insert(&mut nested, &t, 202).await;
    nested.commit().await.unwrap();
    let mut cursor = (0, 0);
    let mut seen = vec![];
    for stage in 0..3 {
        for row in page(&mut other, cursor).await.unwrap() {
            cursor = (row.writer, row.serial);
            if row.tenant_id.as_deref() == Some(&t) {
                seen.push(row.metadata.unwrap()["status"].as_i64().unwrap());
            }
        }
        if stage == 0 {
            assert_eq!(seen, [200]);
            insert(&mut first, &t, 203).await;
            first.commit().await.unwrap();
            eligible(&pool).await;
            first = pool.begin().await.unwrap();
            insert(&mut first, &t, 204).await;
            insert(&mut other, &t, 205).await;
        } else if stage == 1 {
            assert_eq!(seen, [200, 202, 203, 201]);
            first.rollback().await.unwrap();
            eligible(&pool).await;
            first = pool.begin().await.unwrap();
        }
    }
    assert_eq!(seen, [200, 202, 203, 201, 205]);
    drop(first);
    drop(other);
    cleanup(pool).await;
}

#[tokio::test]
async fn filtered_page_resume_deletion_and_console_finish() {
    let Some(pool) = database().await else { return };
    enable(&pool).await;
    let t = unique();
    let mut tx = pool.begin().await.unwrap();
    let other = unique();
    sqlx::query(
        "INSERT INTO interactions(tenant_id,id,uid,method,plane,status)
        SELECT CASE WHEN n <= 128 THEN $1 ELSE $2 END,n::text,'marker','marker','grpc',n
        FROM generate_series(1,280) n",
    )
    .bind(&other)
    .bind(&t)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO console_actions(tenant_id,id,at,instance_id,session_id,auth_kind,
        issuer,subject,display_name,product,action,target,outcome,detail,reason,refusal_code,decision_id)
        VALUES ($1,$2,now(),'marker','marker','token','marker','marker','marker','server',
        'sign-in','marker','unknown','marker','marker','marker','marker')",
    )
    .bind(&t)
    .bind(uuid::Uuid::new_v4())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE console_actions SET outcome='ok',duration_ms=30 WHERE tenant_id=$1")
        .bind(&t)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM interactions WHERE tenant_id=$1 AND id='230'")
        .bind(&t)
        .execute(&pool)
        .await
        .unwrap();
    let mut c = pool.acquire().await.unwrap();
    let mut cursor = (0, 0);
    eligible(&pool).await;
    let mut rows = vec![];
    loop {
        let p = page(&mut c, cursor).await.unwrap();
        if p.is_empty() {
            break;
        }
        assert!(p.len() <= 128);
        for row in p {
            assert!((row.writer, row.serial) > cursor);
            cursor = (row.writer, row.serial);
            if row.tenant_id.as_deref() == Some(&t) {
                rows.push(row.record());
            }
        }
    }
    assert_eq!(rows.len(), 154);
    assert_eq!(rows[101]["gap"], "retention");
    assert_eq!(rows[152]["outcome"], "unknown");
    assert_eq!(rows[152]["action"], "sign-in");
    assert_eq!(rows[153]["outcome"], "ok");
    assert!(!json!(rows).to_string().contains("marker"));
    drop(c);
    cleanup(pool).await;
}

use crate::test_support::{
    certs::RunPki,
    stubs::{Reply, Stub, Transport},
};

async fn send(
    client: &reqwest::Client,
    dest: &Destination,
    bytes: &[u8],
) -> Result<i64, &'static str> {
    deliver(client, dest, bytes, &mut None).await
}

async fn config(dir: &std::path::Path, url: &str, form: &str, tenant: &str) -> Export {
    let credential = dir.join("credential");
    tokio::fs::write(&credential, "first-marker").await.unwrap();
    let data = json!({"version":1,"destinations":[{
        "name":unique(),"form":form,"address":url,"credential":{"file":credential},
        "tenants":[tenant]
    }]});
    Export::parse(
        &serde_json::to_vec(&data).unwrap(),
        &OutboundPolicy::plaintext_allowed(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn strict_config_and_observation_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credential");
    tokio::fs::write(&path, "credential-marker").await.unwrap();
    let dest = json!({"name":"marker","form":"https","address":"https://example.invalid",
        "credential":{"file":path}});
    let parse = async |v: Value| {
        Export::parse(
            &serde_json::to_vec(&v).unwrap(),
            &OutboundPolicy::required(),
        )
        .await
    };
    let file = |d: &Value| json!({"version":1,"destinations":[d]});
    assert!(parse(file(&dest)).await.is_ok());
    for bad in [
        json!({"version":2,"destinations":[dest]}),
        json!({"version":1,"destinations":[]}),
        json!({"version":1,"destinations":[dest,dest]}),
        json!({"version":1,"destinations":[dest],"unknown":true}),
    ] {
        assert!(parse(bad).await.is_err());
    }
    for (key, value) in [
        ("unknown", json!(null)),
        ("sources", json!(["other"])),
        ("sources", Value::Null),
        ("tenants", Value::Null),
        ("tenants", json!([])),
        ("address", json!("http://example.invalid")),
        ("address", json!("http://127.0.0.1/")),
        ("address", json!("https://marker@example.invalid")),
        ("address", json!("https://example.invalid/?secret=marker")),
        ("credential", json!({"file":path,"env":"other"})),
        ("credential", json!({"file":dir.path().join("marker")})),
    ] {
        let mut changed = dest.clone();
        changed[key] = value;
        let Err(err) = parse(file(&changed)).await else {
            panic!("accepted {key}")
        };
        assert!(!err.contains("marker"));
    }
    let monitor = Monitor::default();
    assert!(monitor.samples().is_empty());
    let good = parse(file(&dest)).await.unwrap();
    let pin = async |d: Value| {
        parse(file(&d)).await.unwrap().destinations[0]
            .definition
            .clone()
    };
    let mut scoped = dest.clone();
    scoped["address"] = json!("https://EXAMPLE.invalid:443/");
    assert_eq!(pin(scoped.clone()).await, good.destinations[0].definition);
    scoped["tenants"] = json!(["a", "b"]);
    scoped["sources"] = json!(["interactions", "console_actions"]);
    let expected = pin(scoped.clone()).await;
    assert_ne!(expected, good.destinations[0].definition);
    scoped["tenants"] = json!(["b", "a", "a"]);
    scoped["sources"] = json!(["console_actions", "interactions"]);
    assert_eq!(expected, pin(scoped.clone()).await);
    for (key, v) in [
        ("sources", json!(["interactions"])),
        ("tenants", json!(["a"])),
        ("form", json!("otlp")),
        ("address", json!("https://example.invalid/elsewhere")),
    ] {
        let mut changed = scoped.clone();
        changed[key] = v;
        assert_ne!(expected, pin(changed).await);
    }
    good.destinations[0].update(|s| {
        s.failure = "receiver_rejected".into();
        s.pending = true;
    });
    assert!(monitor.0.set(good.destinations).is_ok());
    let output = format!("{} {:?}", monitor.health(), monitor.samples());
    assert!(!output.contains("marker"));
    for word in [
        "receiver_rejected",
        "delay",
        "last success",
        "stored batches",
        "slot",
    ] {
        assert!(output.contains(word))
    }
}

#[tokio::test]
async fn receiver_responses_expiry_and_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let pki = RunPki::generate();
    let stub = Stub::start(&pki, Transport::Plaintext).await;
    let config = config(dir.path(), &stub.url(), "otlp", "tenant").await;
    let d = &config.destinations[0].dest;
    let body = encode(Form::Otlp, 1, &"0".repeat(64), &[json!({"version":1})]).0;
    let client = OutboundPolicy::plaintext_allowed()
        .client_builder()
        .no_proxy()
        .timeout(Duration::from_millis(750))
        .build()
        .unwrap();
    for (reply, expected) in [
        (Reply::Json(408, json!({})), Err("refused")),
        (Reply::Json(503, json!({})), Err("refused")),
        (
            Reply::Redirect(format!("{}/next", stub.url())),
            Err("redirect"),
        ),
        (Reply::Json(400, json!({})), Err("refused")),
        (
            Reply::Json(200, json!({"partialSuccess":{"rejectedLogRecords":"1"}})),
            Ok(1),
        ),
        (
            Reply::Json(200, json!({"partialSuccess":{"errorMessage":"warning"}})),
            Ok(0),
        ),
        (Reply::Json(200, json!({"partialSuccess":{}})), Ok(0)),
        (
            Reply::Json(
                200,
                json!({"partialSuccess":{"rejectedLogRecords":"0","errorMessage":""}}),
            ),
            Ok(0),
        ),
        (
            Reply::Json(200, json!({"partialSuccess":{"rejectedLogRecords":1}})),
            Ok(1),
        ),
        (Reply::Empty, Err("response")),
        (Reply::Hang, Err("timeout")),
        (Reply::Json(200, json!({})), Ok(0)),
    ] {
        stub.set_fallback(reply);
        let before = stub.seen().len();
        assert_eq!(send(&client, d, &body).await, expected);
        assert_eq!(stub.seen().len(), before + 1);
    }
    assert!(stub.saw_value("first-marker"));
    tokio::fs::write(dir.path().join("credential"), "second-marker\n")
        .await
        .unwrap();
    send(&client, d, &body).await.unwrap();
    assert!(stub.saw_value("second-marker"));
    let ca = dir.path().join("ca.pem");
    tokio::fs::write(&ca, pki.ca_pem()).await.unwrap();
    let policy = OutboundPolicy::from_lookup(|k| {
        (k == "MUNARIUM_CA_BUNDLE_FILE").then(|| ca.display().to_string())
    })
    .unwrap();
    let client = policy.client_builder().no_proxy().build().unwrap();
    for (transport, expected) in [(Transport::Tls, Ok(0)), (Transport::Expired, Err("tls"))] {
        let stub = Stub::start(&pki, transport).await;
        stub.set_fallback(Reply::Json(200, json!({})));
        let tls = super::tests::config(dir.path(), &stub.url(), "https", "tenant").await;
        assert_eq!(
            send(&client, &tls.destinations[0].dest, &body).await,
            expected
        );
        assert_eq!(stub.seen().len(), usize::from(expected.is_ok()));
    }
}

#[tokio::test]
async fn lost_response_is_not_a_receipt() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cfg = config(dir.path(), &url, "https", "tenant").await;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"document") {
            let n = socket.read_buf(&mut request).await.unwrap();
            assert!(n > 0);
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nx")
            .await
            .unwrap();
    });
    assert_eq!(
        send(&cfg.client, &cfg.destinations[0].dest, b"document").await,
        Err("network")
    );
    server.await.unwrap();
}

#[tokio::test]
async fn every_source_column_has_an_explicit_decision() {
    let Some(pool) = database().await else { return };
    // Include internal filter and lookup fields in the inventory. They
    // need a decision too, even when absent from the receiver document.
    for (table, used, excluded) in [
        (
            "interactions",
            "tenant_id id created_at plane status latency_ms route_template method",
            "uid session_id request_id runbook_ref collection_ids token_jti request response instance_id application_id grant_subject body_links audit_generation",
        ),
        (
            "console_actions",
            "tenant_id id at auth_kind product action outcome duration_ms",
            "instance_id session_id issuer subject display_name target refusal_code detail token_sign_in_kind decision_id reason",
        ),
        (
            "mcp_invocations",
            "invocation_id tenant_id tool form admitted_at",
            "uid token_jti request_id protocol_version original_invocation_id instance_id dispatched_at outcome outcome_status outcome_at tool_set tool_set_version tool_set_source evidence_table_rows client_name",
        ),
        (
            "audit_trace_reads",
            "tenant_id id admitted_at",
            "uid token_jti session_id ordinal",
        ),
    ] {
        let get = async |schema: &str| -> HashSet<String> {
            sqlx::query_scalar::<_, String>(
                "SELECT column_name::text FROM information_schema.columns
                WHERE table_schema=coalesce(NULLIF($1,''),current_schema()) AND table_name=$2",
            )
            .bind(schema)
            .bind(table)
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .collect()
        };
        for schema in ["", "public"] {
            let columns = get(schema).await;
            let decided: HashSet<String> = used
                .split_whitespace()
                .chain(excluded.split_whitespace())
                .map(str::to_owned)
                .collect();
            assert_eq!(columns, decided, "{schema}.{table}");
        }
    }
    cleanup(pool).await;
}

async fn sender_stopped(slot: &Arc<Slot>) {
    // The monitor and this test both retain the slot after shutdown.
    tokio::time::timeout(Duration::from_secs(2), async {
        while Arc::strong_count(slot) > 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("export task outlived its server");
}

#[tokio::test]
async fn lifecycle_failed_bind_stops_export() {
    let Some((_db, cfg)) = crate::datastore_jobs::drain_tests::isolated_postgres().await else {
        return;
    };
    let state = crate::AppState::new(cfg).await.unwrap();
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = occupied.local_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let export = config(dir.path(), &format!("http://{addr}/"), "https", "test").await;
    let slot = export.destinations[0].clone();
    let error = listeners()
        .run(&state, Some(addr), Some(export))
        .await
        .unwrap_err();
    assert!(error.starts_with("bind gRPC"), "{error}");
    assert!(state.metrics.export.enabled());
    sender_stopped(&slot).await;
}

#[tokio::test]
async fn lifecycle_unacknowledged_export_survives_stop_and_cleanup() {
    use tokio::time::timeout;
    let Some((_db, cfg)) = crate::datastore_jobs::drain_tests::isolated_postgres().await else {
        return;
    };
    let state = crate::AppState::new(cfg.clone()).await.unwrap();
    let pool = state.pg_pool().unwrap();
    let hold = Arc::new(tokio::sync::Notify::new());
    let (url, mut received, receiver) = batch_receiver(0, Some(hold.clone())).await;
    let dir = tempfile::tempdir().unwrap();
    let export = config(dir.path(), &url, "https", "test").await;
    let slot = export.destinations[0].clone();
    let client = export.client.clone();
    assert!(!prepare(pool, &slot, &slot.definition).await.unwrap());
    insert(&mut pool.acquire().await.unwrap(), "test", 200).await;
    eligible(pool).await;
    assert!(prepare(pool, &slot, &slot.definition).await.unwrap());
    let frozen = pending(pool).await;
    let mut guard = pool.begin().await.unwrap();
    sqlx::query(munarium_store_pg::audit_export::PREPARE_LOCK)
        .execute(&mut *guard)
        .await
        .unwrap();
    let mut tasks = crate::Planes::new();
    let shutdown = listeners()
        .start(&state, &mut tasks, None, Some(export))
        .await
        .unwrap();
    let first = timeout(Duration::from_secs(5), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.as_ref(), frozen);
    shutdown.request();
    timeout(Duration::from_secs(2), async {
        assert!(!crate::drain(&state, tasks, shutdown).await);
        sender_stopped(&slot).await;
    })
    .await
    .expect("stop waited for the receiver");
    let count = async || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_export_events")
            .fetch_one(pool)
            .await
            .unwrap()
    };
    assert_eq!(count().await, 1);
    guard.commit().await.unwrap();
    // Cleanup must run even without a configured destination.
    let next = crate::AppState::new(cfg).await.unwrap();
    let mut tasks = crate::Planes::new();
    let shutdown = listeners()
        .start(&next, &mut tasks, None, None)
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while count().await != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("cleanup did not resume");
    assert_eq!(pending(pool).await, frozen);
    hold.notify_one();
    let replay = tick(next.pg_pool().unwrap(), &slot, &slot.definition, &client);
    let check = async {
        assert_eq!(received.recv().await.unwrap().as_ref(), frozen);
        hold.notify_one();
    };
    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(replay, check)
    })
    .await
    .unwrap();
    assert!(result.unwrap());
    assert!(slot.update(|s| s.last_success.is_some()));
    shutdown.request();
    assert!(!crate::drain(&next, tasks, shutdown).await);
    receiver.abort();
}

async fn delete_interactions(c: &mut PgConnection, t: &str) {
    sqlx::query("DELETE FROM interactions WHERE tenant_id=$1")
        .bind(t)
        .execute(c)
        .await
        .unwrap();
}

async fn age_events(pool: &PgPool) {
    sqlx::query("UPDATE audit_export_events SET indexed_at=now()-interval '31 days'")
        .execute(pool)
        .await
        .unwrap();
}

async fn age_registrations(pool: &PgPool) {
    sqlx::query("UPDATE audit_export_registrations SET configured_at=now()-interval '31 days'")
        .execute(pool)
        .await
        .unwrap();
}

async fn pending(pool: &PgPool) -> Vec<u8> {
    sqlx::query_scalar("SELECT pending FROM audit_export_destinations")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn durable_retry_one_sender_filters_losses_and_gaps() {
    let Some(pool) = database().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let stub = Stub::start(&RunPki::generate(), Transport::Plaintext).await;
    let t = unique();
    let cfg = config(dir.path(), &stub.url(), "https", &t).await;
    let slot = &cfg.destinations[0];
    assert!(!prepare(&pool, slot, &slot.definition).await.unwrap());
    let def = &slot.definition;
    let mut c = pool.acquire().await.unwrap();
    insert(&mut c, &t, 201).await;
    insert(&mut c, "wrong-tenant", 403).await;
    eligible(&pool).await;
    // A process can stop after prepare without opening a connection.
    assert!(prepare(&pool, slot, def).await.unwrap());
    let original = pending(&pool).await;
    let doc: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(doc["records"].as_array().unwrap().len(), 1);
    assert_eq!(doc["records"][0]["route"], "GET /v1/collections");
    assert!(!String::from_utf8_lossy(&original).contains("marker"));
    assert!(stub.seen().is_empty());
    assert!(!tick(&pool, slot, "different", &cfg.client).await.unwrap());
    assert_eq!(slot.update(|s| s.failure.clone()), "configuration");
    assert!(stub.seen().is_empty());
    stub.set_fallback(Reply::Json(503, json!({})));
    assert!(!tick(&pool, slot, def, &cfg.client).await.unwrap());
    assert_eq!(pending(&pool).await, original);
    insert(&mut c, &t, 202).await;
    delete_interactions(&mut c, &t).await;
    let monitor = Monitor::default();
    assert!(monitor.0.set(cfg.destinations.clone()).is_ok());
    monitor.loss("wrong-tenant", false);
    monitor.loss(&t, false);
    monitor.loss(&t, true);
    // Simulate a complete send followed by process loss before committing its receipt.
    stub.set_fallback(Reply::MatchJson {
        request: doc.clone(),
        status: 200,
        response: json!({}),
    });
    let mut sender = pool.begin().await.unwrap();
    sqlx::query("SELECT name FROM audit_export_destinations FOR UPDATE")
        .execute(&mut *sender)
        .await
        .unwrap();
    assert!(!tick(&pool, slot, def, &cfg.client).await.unwrap());
    assert_eq!(stub.seen().len(), 1);
    send(&cfg.client, &slot.dest, &original).await.unwrap();
    sender.rollback().await.unwrap();
    assert_eq!(pending(&pool).await, original);
    sqlx::query("UPDATE audit_export_destinations SET retry_at=now()")
        .execute(&pool)
        .await
        .unwrap();
    assert!(tick(&pool, slot, def, &cfg.client).await.unwrap());
    assert_eq!(stub.seen().len(), 3);
    eligible(&pool).await;
    assert!(prepare(&pool, slot, def).await.unwrap());
    let next: Value = serde_json::from_slice(&pending(&pool).await).unwrap();
    assert_eq!(next["number"], 2);
    assert_eq!(next["previous"], doc["hash"]);
    let rows = next["records"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["gap"], "retention");
    assert_eq!(rows[1]["gap"], "capture_dropped");
    assert_eq!(rows[1]["count"], 1);
    assert_eq!(rows[2]["gap"], "insert_failed");
    drop(c);
    cleanup(pool).await;
}

#[tokio::test]
async fn partial_otlp_advances_and_marks_the_next_batch_until_success() {
    let Some(pool) = database().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let stub = Stub::start(&RunPki::generate(), Transport::Plaintext).await;
    let t = unique();
    let cfg = config(dir.path(), &stub.url(), "otlp", &t).await;
    let slot = &cfg.destinations[0];
    assert!(!prepare(&pool, slot, &slot.definition).await.unwrap());
    stub.set_fallback(Reply::Json(
        200,
        json!({"partialSuccess":{"rejectedLogRecords":"1"}}),
    ));
    sqlx::query(
        "INSERT INTO mcp_invocations(invocation_id,tenant_id,uid,token_jti,request_id,
        tool,protocol_version,form,original_invocation_id,instance_id,tool_set,outcome,client_name)
        VALUES ('marker',$1,'marker','marker','marker','private-marker','marker','read',
        'marker','marker','marker','marker','marker')",
    )
    .bind(&t)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO audit_trace_reads(tenant_id,uid,session_id,token_jti,ordinal)
        VALUES ($1,'marker','marker','marker',1)",
    )
    .bind(&t)
    .execute(&pool)
    .await
    .unwrap();
    eligible(&pool).await;
    let def = &slot.definition;
    assert!(prepare(&pool, slot, def).await.unwrap());
    let body = String::from_utf8(pending(&pool).await).unwrap();
    assert!(!body.contains("marker"));
    assert!(
        body.contains("audit_trace_reads")
            && body.contains("mcp_invocations")
            && body.contains("unlisted")
    );
    assert!(!tick(&pool, slot, def, &cfg.client).await.unwrap());
    expire_pause(&pool, 0).await;
    assert!(
        slot.update(|s| s.failure == "receiver_rejected" && !s.pending && s.last_success.is_none())
    );
    assert!(prepare(&pool, slot, def).await.unwrap());
    let bytes = pending(&pool).await;
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        doc["resourceLogs"][0]["scopeLogs"][0]["scope"]["attributes"][0]["value"]["intValue"],
        "2"
    );
    let record: Value = serde_json::from_str(
        doc["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["body"]["stringValue"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(record["gap"], "receiver_rejected");
    assert_eq!(record["count"], 1);
    stub.set_fallback(Reply::Json(401, json!({})));
    assert!(!tick(&pool, slot, def, &cfg.client).await.unwrap());
    assert!(slot.update(|s| s.failure == "receiver_rejected" && s.pending));
    assert_eq!(pending(&pool).await, bytes);
    tokio::fs::write(dir.path().join("credential"), "renewed-marker")
        .await
        .unwrap();
    sqlx::query("UPDATE audit_export_destinations SET retry_at=now()")
        .execute(&pool)
        .await
        .unwrap();
    stub.set_fallback(Reply::Json(
        200,
        json!({"partialSuccess":{"rejectedLogRecords":"0","errorMessage":"note"}}),
    ));
    assert!(tick(&pool, slot, def, &cfg.client).await.unwrap());
    assert!(stub.saw_value("renewed-marker"));
    assert!(slot.update(|s| s.failure.is_empty() && s.last_success.is_some()));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT number FROM audit_export_destinations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    cleanup(pool).await;
}

fn interaction(tenant: &str) -> crate::interactions::InteractionRecord {
    crate::interactions::InteractionRecord {
        captured: [false; 2],
        tenant_id: tenant.into(),
        uid: "marker".into(),
        session_id: None,
        request_id: "marker".into(),
        plane: "rest",
        method: "GET /marker".into(),
        route_template: None,
        runbook_ref: None,
        collection_ids: None,
        token_jti: None,
        owner: None,
        request: Some(json!("marker")),
        response: None,
        status: Some(200),
        latency_ms: 1,
    }
}

#[tokio::test]
async fn interaction_flush_counts_only_final_failures_for_selected_tenants() {
    let Some((_db, cfg)) = crate::datastore_jobs::drain_tests::isolated_postgres().await else {
        return;
    };
    let state = crate::AppState::new(cfg).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), "https://example.invalid", "https", "selected").await;
    assert!(state.metrics.export.0.set(cfg.destinations.clone()).is_ok());
    // One good row and two invalid rows in a single sealed batch. A
    // rejected statement must not charge the good row during isolation.
    state.interactions_tx.record(interaction("selected"));
    for tenant in ["selected", "excluded"] {
        let mut bad = interaction(tenant);
        bad.uid.push('\0');
        state.interactions_tx.record(bad);
    }
    state.interactions_tx.flush().await;
    let losses = &cfg.destinations[0].losses;
    assert_eq!(losses[1].load(Ordering::Relaxed), 1);
    assert_eq!(losses[0].load(Ordering::Relaxed), 0);
    for tenant in ["selected", "excluded"] {
        state.interactions_tx.record(interaction(tenant));
    }
    assert_eq!(losses[0].load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn saturated_interaction_channel_reports_only_selected_tenants() {
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        None,
        crate::config::AuthMode::Disabled,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), "https://example.invalid", "https", "selected").await;
    assert!(state.metrics.export.0.set(cfg.destinations.clone()).is_ok());
    let sender = &state.interactions_tx;
    // The current-thread runtime cannot poll the writer before we yield.
    for _ in 0..sender.max_capacity() {
        state.interactions_tx.record(interaction("selected"));
    }
    assert_eq!(sender.capacity(), 0);
    for tenant in ["selected", "excluded"] {
        state.interactions_tx.record(interaction(tenant));
    }
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_interactions_dropped_total", ""),
        2
    );
    assert_eq!(cfg.destinations[0].losses[0].load(Ordering::Relaxed), 1);
    let scrape = crate::metrics::render(&state);
    assert!(scrape.contains("munarium_audit_export_delay_seconds{slot=\"1\"}"));
    assert!(!scrape.contains("marker"));
}

#[tokio::test]
async fn byte_bound_resumes_at_the_first_unpacked_record() {
    let Some(pool) = database().await else { return };
    let dir = tempfile::tempdir().unwrap();
    // A short UTF-8 field can take many more bytes after JSON encoding.
    let t = "\u{1}".repeat(256);
    let (url, mut received, receiver) = batch_receiver(0, None).await;
    let cfg = config(dir.path(), &url, "otlp", &t).await;
    let slot = &cfg.destinations[0];
    assert!(!prepare(&pool, slot, &slot.definition).await.unwrap());
    sqlx::query(
        "INSERT INTO console_actions (tenant_id,id,at,instance_id,auth_kind,product,
        action,outcome,duration_ms) SELECT $1,gen_random_uuid(),now(),'marker','token','server',
        'collection.index.activate','unreachable',123456789 FROM generate_series(1,128)",
    )
    .bind(&t)
    .execute(&pool)
    .await
    .unwrap();
    eligible(&pool).await;
    sqlx::query("UPDATE audit_export_destinations SET rejected=9")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE audit_export_registrations SET expired_count=11")
        .execute(&pool)
        .await
        .unwrap();
    let mut gaps = vec![];
    let mut ids = HashSet::new();
    let mut batches = 0;
    while prepare(&pool, slot, &slot.definition).await.unwrap() {
        let bytes = pending(&pool).await;
        assert!(bytes.len() <= MAX_BYTES);
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let logs = body["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .unwrap();
        assert!(logs.len() <= 128);
        for item in logs {
            let record: Value =
                serde_json::from_str(item["body"]["stringValue"].as_str().unwrap()).unwrap();
            if record.get("gap").is_some() {
                gaps.push(record["count"].as_i64().unwrap());
                continue;
            }
            assert!(ids.insert(record["event"].as_str().unwrap().to_string()));
        }
        batches += 1;
        assert!(tick(&pool, slot, &slot.definition, &cfg.client)
            .await
            .unwrap());
        assert_eq!(received.try_recv().unwrap().as_ref(), bytes.as_slice());
    }
    receiver.abort();
    assert!(batches >= 2);
    assert_eq!(ids.len(), 128);
    assert_eq!(gaps, [9, 11]);
    cleanup(pool).await;
}

// Exercise the same shared lock as prepare. The network lock is separate.
#[tokio::test]
async fn off_boundary_and_expiry_respect_filters_pending_and_active_pages() {
    let Some(pool) = database().await else { return };
    let mut c = pool.acquire().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stub = Stub::start(&RunPki::generate(), Transport::Plaintext).await;
    stub.set_fallback(Reply::Json(200, json!({})));
    let t = unique();
    insert(&mut c, &t, 200).await;
    let count = async || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_export_events")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(count().await, 0);
    let first = config(dir.path(), &stub.url(), "https", &t).await;
    let slot = &first.destinations[0];
    let def = &slot.definition;
    assert!(!prepare(&pool, slot, def).await.unwrap());
    insert(&mut c, &t, 201).await;
    eligible(&pool).await;
    assert!(prepare(&pool, slot, def).await.unwrap());
    let frozen = pending(&pool).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&frozen).unwrap()["records"][0]["status"],
        201
    );
    // A second name does not inherit earlier index history.
    let second = config(dir.path(), &stub.url(), "https", &t).await;
    let other = &second.destinations[0];
    assert!(prepare(&pool, other, &other.definition).await.unwrap());
    assert!(!other.update(|s| s.pending));
    let mut guard = pool.begin().await.unwrap();
    sqlx::query(munarium_store_pg::audit_export::PREPARE_LOCK)
        .execute(&mut *guard)
        .await
        .unwrap();
    assert_eq!(sweep(&pool).await.unwrap(), 0);
    assert_eq!(count().await, 1);
    guard.commit().await.unwrap();
    assert_eq!(sweep(&pool).await.unwrap(), 1);
    assert_eq!(count().await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT pending FROM audit_export_destinations WHERE name=$1"
        )
        .bind(&slot.dest.name)
        .fetch_one(&pool)
        .await
        .unwrap(),
        frozen
    );
    insert(&mut c, &t, 202).await;
    insert(&mut c, "excluded", 203).await;
    eligible(&pool).await;
    assert!(prepare(&pool, other, &other.definition).await.unwrap());
    age_events(&pool).await;
    // A delivery in progress must not block cleanup of later events.
    let mut sender = pool.begin().await.unwrap();
    sqlx::query("SELECT name FROM audit_export_destinations FOR UPDATE")
        .execute(&mut *sender)
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), sweep(&pool))
            .await
            .unwrap()
            .unwrap(),
        2
    );
    sender.rollback().await.unwrap();
    assert_eq!(count().await, 0);
    assert!(tick(&pool, slot, def, &first.client).await.unwrap());
    assert!(prepare(&pool, slot, def).await.unwrap());
    let bytes: Vec<u8> =
        sqlx::query_scalar("SELECT pending FROM audit_export_destinations WHERE name=$1")
            .bind(&slot.dest.name)
            .fetch_one(&pool)
            .await
            .unwrap();
    let gap = serde_json::from_slice::<Value>(&bytes).unwrap();
    assert_eq!(gap["records"][0]["gap"], "retention");
    assert_eq!(gap["records"][0]["count"], 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT sum(expired_count)::bigint FROM audit_export_registrations"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    assert!(tick(&pool, slot, def, &first.client).await.unwrap());
    insert(&mut c, &t, 204).await;
    age_registrations(&pool).await;
    insert(&mut c, &t, 205).await;
    assert_eq!(count().await, 1);
    assert_eq!(sweep(&pool).await.unwrap(), 1);
    assert_eq!(count().await, 0);
    drop(c);
    cleanup(pool).await;
}

#[tokio::test]
async fn fixed_grpc_method_and_unknown_names() {
    let Some(pool) = database().await else { return };
    enable(&pool).await;
    sqlx::query(
        "INSERT INTO interactions(tenant_id,id,uid,method,plane,status,route_template)
        VALUES ('t','1','u','/mmp.v1.QueryService/GetHead','grpc',0,NULL),
        ('t','2','u','/mmp.v1.QueryService/private-marker','grpc',0,NULL),
        ('t','3','u','GET /private-marker','rest',200,'GET /private-marker')",
    )
    .execute(&pool)
    .await
    .unwrap();
    eligible(&pool).await;
    let mut c = pool.acquire().await.unwrap();
    let events = page(&mut c, (0, 0)).await.unwrap();
    let rows: Vec<_> = events.iter().map(Event::record).collect();
    assert_eq!(rows[0]["method"], "/mmp.v1.QueryService/GetHead");
    assert_eq!(rows[1]["method"], "unlisted");
    assert_eq!(rows[2]["route"], "unlisted");
    assert!(!json!(rows).to_string().contains("private-marker"));
    drop(c);
    cleanup(pool).await;
}

#[test]
fn recorded_console_keys_are_listed() {
    // Check inactive paths too. The assertion at the common audit writer
    // also catches a computed action key whenever a test records one.
    let audit = include_str!("../console_audit.rs")
        .split("fn public_id")
        .next()
        .unwrap();
    let matrix = include_str!("../dashboard/matrix/operate.rs")
        .split("fn key(self)")
        .nth(1)
        .unwrap()
        .split("\n    }")
        .next()
        .unwrap();
    let mut n = 0;
    for part in [audit, matrix] {
        for word in part.split('"').skip(1).step_by(2) {
            if word.contains('.') || word.starts_with("sign-") {
                assert!(known_action(word), "unlisted action {word}");
                assert!(
                    crate::dashboard::permissions::classified_action(word),
                    "unclassified console action {word}"
                );
                n += 1;
            }
        }
    }
    assert!(n >= 30);
}

async fn batch_receiver(
    rejected: i64,
    hold: Option<Arc<tokio::sync::Notify>>,
) -> (
    String,
    tokio::sync::mpsc::Receiver<axum::body::Bytes>,
    tokio::task::JoinHandle<()>,
) {
    // Read the whole body before responding. An early HTTP reply may
    // terminate a large upload before it has reached the receiver.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (sent, received) = tokio::sync::mpsc::channel(1);
    let app = axum::Router::new().route(
        "/",
        axum::routing::post(move |body: axum::body::Bytes| {
            let sent = sent.clone();
            let hold = hold.clone();
            async move {
                sent.try_send(body).unwrap();
                if let Some(hold) = hold {
                    hold.notified().await;
                }
                let reply = if rejected > 0 {
                    json!({"partialSuccess":{"rejectedLogRecords":rejected.to_string()}})
                } else {
                    json!({})
                };
                axum::Json(reply)
            }
        }),
    );
    let receiver = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, received, receiver)
}

// Advance the test clock only after checking the persisted delay. No
// retry hot loop may depend on a sleep local to a single replica.
async fn expire_pause(pool: &PgPool, expected: i32) {
    let (attempts, remaining): (i32, f64) = sqlx::query_as(
        "SELECT attempts,extract(epoch FROM retry_at-clock_timestamp())::float8
         FROM audit_export_destinations",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(attempts, expected);
    let base = 1u32 << expected.saturating_sub(1).max(0);
    assert!(
        remaining > 0.0 && remaining < f64::from(base + 1),
        "{remaining}"
    );
    if expected > 1 {
        assert!(remaining > f64::from(base - 1), "{remaining}");
    }
    sqlx::query("UPDATE audit_export_destinations SET retry_at=now()")
        .execute(pool)
        .await
        .unwrap();
}

fn log_records(bytes: &[u8]) -> Vec<Value> {
    let doc: Value = serde_json::from_slice(bytes).unwrap();
    doc["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| serde_json::from_str(item["body"]["stringValue"].as_str().unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn rejecting_every_record_does_not_starve_the_remaining_events() {
    let Some(pool) = database().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let (url, mut received, receiver) = batch_receiver(999, None).await;
    let tenant = unique();
    let cfg = config(dir.path(), &url, "otlp", &tenant).await;
    let slot = &cfg.destinations[0];
    let def = &slot.definition;
    assert!(!prepare(&pool, slot, def).await.unwrap());
    sqlx::query(
        "INSERT INTO interactions(tenant_id,id,uid,method,plane,status)
        SELECT $1,n::text,'u','marker','rest',n FROM generate_series(1,200) AS sample(n) ORDER BY sample.n",
    )
    .bind(&tenant)
    .execute(&pool)
    .await
    .unwrap();
    eligible(&pool).await;
    let mut seen = Vec::new();
    let mut counts = Vec::new();
    // The receiver overstates the count, so this also exercises the cap.
    for (attempt, expected) in [(1, 128), (2, 73), (3, 1)] {
        assert!(!tick(&pool, slot, def, &cfg.client).await.unwrap());
        let bytes = received.try_recv().unwrap();
        assert!(bytes.len() <= MAX_BYTES);
        let rows = log_records(&bytes);
        assert_eq!(rows.len(), expected);
        for r in rows {
            if r["gap"] == "receiver_rejected" {
                counts.push(r["count"].as_i64().unwrap());
            } else {
                seen.push(r["status"].as_i64().unwrap());
            }
        }
        assert!(!tick(&pool, slot, def, &cfg.client).await.unwrap());
        assert!(received.try_recv().is_err());
        expire_pause(&pool, attempt).await;
    }
    assert_eq!(seen, (1..=200).collect::<Vec<_>>());
    assert_eq!(counts, [128, 72]);
    assert!(!tick(&pool, slot, def, &cfg.client).await.unwrap());
    assert!(received.try_recv().is_err());
    assert!(
        slot.update(|s| s.failure == "receiver_rejected" && !s.pending && s.last_success.is_none())
    );
    let number: i64 = sqlx::query_scalar("SELECT number FROM audit_export_destinations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(number, 3);
    receiver.abort();
    cleanup(pool).await;
}

#[tokio::test]
async fn one_rejection_per_batch_resets_the_pause_but_preserves_failure() {
    let Some(pool) = database().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let (url, mut received, receiver) = batch_receiver(1, None).await;
    let tenant = unique();
    let cfg = config(dir.path(), &url, "otlp", &tenant).await;
    let slot = &cfg.destinations[0];
    let def = &slot.definition;
    assert!(!prepare(&pool, slot, def).await.unwrap());
    // Start with a long refusal streak. Even the first progressing
    // response must use the shortest pause, without moving last success.
    let last: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE audit_export_destinations SET attempts=6,last_success=now()-interval '1 day'
         RETURNING last_success",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO interactions(tenant_id,id,uid,method,plane,status)
        SELECT $1,n::text,'u','marker','rest',n FROM generate_series(1,500) AS sample(n)
        ORDER BY sample.n",
    )
    .bind(&tenant)
    .execute(&pool)
    .await
    .unwrap();
    eligible(&pool).await;
    let mut seen = vec![];
    for batch in 1..=4 {
        assert!(!tick(&pool, slot, def, &cfg.client).await.unwrap());
        let rows = log_records(&received.try_recv().unwrap());
        assert!(rows.len() > 1);
        seen.extend(rows.iter().filter_map(|r| r["status"].as_i64()));
        assert!(slot.update(|s| s.failure == "receiver_rejected" && s.last_success == Some(last)));
        let number: i64 = sqlx::query_scalar("SELECT number FROM audit_export_destinations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(number, batch);
        expire_pause(&pool, 0).await;
    }
    assert_eq!(seen, (1..=500).collect::<Vec<_>>());
    receiver.abort();
    cleanup(pool).await;
}

#[tokio::test]
async fn resumption_records_one_global_interval_per_name_after_a_real_outage() {
    let Some(pool) = database().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let tenant = unique();
    let a = config(dir.path(), "https://example.invalid", "https", &tenant).await;
    let b = config(dir.path(), "https://example.invalid", "https", &tenant).await;
    let x = &a.destinations[0];
    let y = &b.destinations[0];
    for s in [x, y] {
        assert!(!prepare(&pool, s, &s.definition).await.unwrap());
    }
    sqlx::query("UPDATE audit_export_registrations SET configured_at=now()-interval '32 days' WHERE name=$1")
        .bind(&x.dest.name).execute(&pool).await.unwrap();
    // The other replica was still configured.
    assert!(!prepare(&pool, x, &x.definition).await.unwrap());
    let start: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE audit_export_registrations
        SET configured_at=now()-interval '31 days' RETURNING configured_at+interval '30 days'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut c = pool.acquire().await.unwrap();
    insert(&mut c, &tenant, 201).await;
    assert!(page(&mut c, (0, 0)).await.unwrap().is_empty());
    // Mismatched configuration cannot reopen the stream.
    assert!(!prepare(&pool, x, "other").await.unwrap());
    let (a1, b1) = tokio::join!(
        prepare(&pool, x, &x.definition),
        prepare(&pool, y, &y.definition)
    );
    a1.unwrap();
    b1.unwrap();
    eligible(&pool).await;
    let end: DateTime<Utc> =
        sqlx::query_scalar("SELECT min(configured_at) FROM audit_export_registrations")
            .fetch_one(&pool)
            .await
            .unwrap();
    let gaps = page(&mut c, (0, 0)).await.unwrap();
    assert_eq!(gaps.len(), 2);
    for s in [x, y] {
        let gap = gaps
            .iter()
            .find(|e| e.destination.as_ref() == Some(&s.dest.name))
            .unwrap()
            .record();
        assert_eq!(gap["gap"], "capture_off");
        assert_eq!(gap["start"], json!(start));
        assert_eq!(gap["end"], json!(end));
        assert!(end > start);
        assert!(prepare(&pool, s, &s.definition).await.unwrap());
        let bytes: Vec<u8> =
            sqlx::query_scalar("SELECT pending FROM audit_export_destinations WHERE name=$1")
                .bind(&s.dest.name)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["records"],
            json!([gap])
        );
    }
    insert(&mut c, &tenant, 202).await;
    eligible(&pool).await;
    let rows = page(&mut c, (0, 0)).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].record()["status"], 202);
    drop(c);
    cleanup(pool).await;
}

#[tokio::test]
async fn two_person_export_only_carries_the_public_decision_reference() {
    use munarium_store_pg::console_approvals::{audit, Decision};
    let Some(pool) = database().await else { return };
    enable(&pool).await;
    let tenant = unique();
    let id = uuid::Uuid::now_v7();
    let mut tx = pool.begin().await.unwrap();
    for action in ["approval.file", "approval.approve", "approval.decline"] {
        audit(
            &mut tx,
            Decision {
                tenant: &tenant,
                instance: "marker-instance",
                session: "marker-session",
                issuer: "marker-issuer",
                subject: "marker-subject",
                direct: action == "approval.approve",
                id,
                action,
            },
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    eligible(&pool).await;
    let mut db = pool.acquire().await.unwrap();
    let rows = page(&mut db, (0, 0)).await.unwrap();
    assert_eq!(rows.len(), 6);
    for (pair, action) in rows.as_chunks::<2>().0.iter().zip([
        "approval.file",
        "approval.approve",
        "approval.decline",
    ]) {
        for (row, phase) in pair.iter().zip(["attempt", "finish"]) {
            let record = row.record();
            assert_eq!(record["approval_id"], id.to_string());
            assert_eq!(record["action"], action);
            assert_eq!(record["phase"], phase);
            assert!(!record.to_string().contains("marker"));
            assert!(
                record.get("reason").is_none()
                    && record.get("request").is_none()
                    && record.get("receipt").is_none()
            );
        }
    }
    drop(db);
    cleanup(pool).await;
}
