// SPDX-License-Identifier: Apache-2.0
use super::*;
use serde_json::{json, Value};
use uuid::Uuid;

async fn parse(dest: Value, policy: &OutboundTls) -> Result<Export, &'static str> {
    let data = json!({"version":1,"destinations":[dest]}).to_string();
    Export::parse(data.as_bytes(), policy).await
}

#[tokio::test]
async fn https_export_pins_with_credential_and_rejects_other_forms() {
    let path = std::env::temp_dir().join(format!("audit-{}", Uuid::new_v4()));
    std::fs::write(&path, "test-key\n").unwrap();
    let mut dest = json!({"name":"logs","form":"https","address":"https://EXAMPLE.org:443/in",
        "tenants":["b","a","a"],"credential":{"file":path}});
    let required = OutboundTls::required();
    let export = parse(dest.clone(), &required).await.unwrap();
    assert_eq!(
        export.slots[0].stream.definition,
        json!(["https", "https://example.org/in", ["a", "b"]]).to_string()
    );
    for (key, value) in [
        ("tenants", json!([])),
        ("tenants", Value::Null),
        ("sources", json!(["journal"])),
        ("form", json!("unknown")),
        ("credential", json!("inline")),
        ("credential", Value::Null),
        ("address", json!("https://user@example.org/")),
        ("address", json!("https://example.org/?key")),
        ("address", json!("https://example.org/#fragment")),
        ("address", json!("http://example.org")),
        ("address", json!("http://localhost/")),
    ] {
        let mut bad = dest.clone();
        bad[key] = value;
        assert!(parse(bad, &OutboundTls::optional()).await.is_err(), "{key}");
    }
    dest["address"] = json!("http://127.0.0.1/in");
    assert!(parse(dest.clone(), &required).await.is_err());
    assert!(parse(dest.clone(), &OutboundTls::optional()).await.is_ok());
    std::fs::remove_file(path).unwrap();
    assert!(parse(dest, &OutboundTls::optional()).await.is_err());
}

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

async fn receiver(host: &str) -> (TcpListener, TlsAcceptor, OutboundTls) {
    let generated = rcgen::generate_simple_self_signed(vec![host.into()]).unwrap();
    let trust = OutboundTls::required()
        .with_ca_bundle_pem("test", generated.cert.pem().as_bytes())
        .unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der());
    let server = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![generated.cert.der().clone()], key.into())
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    (listener, TlsAcceptor::from(Arc::new(server)), trust)
}

async fn receive(listener: &TcpListener, tls: &TlsAcceptor, key: &str, response: &str) -> Vec<u8> {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut stream = tls.accept(tcp).await.unwrap();
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        header.push(stream.read_u8().await.unwrap());
        assert!(header.len() < 8192);
    }
    let header = String::from_utf8(header).unwrap().to_ascii_lowercase();
    assert!(header.starts_with("post /audit http/1.1\r\n"));
    assert!(header.contains(&format!("\r\nauthorization: bearer {key}\r\n")));
    let n: usize = header
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut body = vec![0; n];
    stream.read_exact(&mut body).await.unwrap();
    if !response.is_empty() {
        stream.write_all(response.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    }
    body
}

#[tokio::test]
async fn https_checks_trust_and_name_and_never_follows_redirects() {
    let path = std::env::temp_dir().join(format!("audit-{}", Uuid::new_v4()));
    std::fs::write(&path, "fixture").unwrap();
    for name in ["localhost", "127.0.0.1"] {
        let (listener, tls, trust) = receiver(name).await;
        let dest = json!({"name":"test","form":"https","address":format!("https://{}/audit",listener.local_addr().unwrap()),"credential":{"file":path}});
        let export = parse(dest.clone(), &trust).await.unwrap();
        let untrusted = parse(dest, &OutboundTls::required()).await.unwrap();
        let client = if name == "localhost" {
            &export.client
        } else {
            &untrusted.client
        };
        let send = async { deliver(client, &export.slots[0], b"example", &mut None).await };
        let recv = async {
            assert!(tls
                .accept(listener.accept().await.unwrap().0)
                .await
                .is_err());
        };
        let (result, peer) = tokio::join!(send, timeout(Duration::from_secs(7), recv));
        assert!(
            peer.is_ok(),
            "TLS handshake stalled for {name} with {result:?}"
        );
        assert!(result.is_err());
        if name == "127.0.0.1" {
            for (line, expected) in [
                ("307 Temporary Redirect\r\nLocation: /elsewhere", "redirect"),
                ("429 Too Many Requests\r\nRetry-After: 21", "refused"),
            ] {
                let reply =
                    format!("HTTP/1.1 {line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let mut after = None;
                let (result, body) = tokio::join!(
                    deliver(&export.client, &export.slots[0], b"example", &mut after),
                    timeout(
                        Duration::from_secs(7),
                        receive(&listener, &tls, "fixture", &reply)
                    )
                );
                let body = body
                    .unwrap_or_else(|_| panic!("response stalled for {expected} with {result:?}"));
                assert_eq!(body, b"example");
                assert_eq!(result, Err(expected));
                assert_eq!(after, (expected == "refused").then_some(21));
            }
        }
    }
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn https_replays_after_lost_response_and_credential_rotation() {
    use munarium_matrix_store::{journal::JournalRecord, MatrixStore};
    let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
    let store = MatrixStore::connect(&url, 5).await.unwrap();
    store.migrate().await.unwrap();
    let (listener, tls, trust) = receiver("127.0.0.1").await;
    let tenant = Uuid::new_v4().to_string();
    let path = std::env::temp_dir().join(format!("audit-{tenant}"));
    std::fs::write(&path, "first").unwrap();
    let dest = json!({"name":tenant,"form":"https","address":format!("https://{}/audit",listener.local_addr().unwrap()),
        "credential":{"file":path},"tenants":[tenant]});
    let export = parse(dest.clone(), &trust).await.unwrap();
    let status = Mutex::default();
    let slot = &export.slots[0];
    let pool = store.pool();
    slot.step(pool, &export.client, &status).await.unwrap();
    store
        .journal(&tenant, JournalRecord::new("sync", "ok"))
        .await
        .unwrap();
    let (sent, body) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            slot.step(pool, &export.client, &status),
            receive(&listener, &tls, "first", "")
        )
    })
    .await
    .unwrap();
    assert!(!sent.unwrap());
    assert!(status.lock().unwrap().pending);
    drop(export);
    std::fs::write(&path, "second").unwrap();
    let replica = parse(dest, &trust).await.unwrap();
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let (sent, replayed) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            replica.slots[0].step(pool, &replica.client, &status),
            receive(
                &listener,
                &tls,
                "second",
                "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"
            )
        )
    })
    .await
    .unwrap();
    assert!(sent.unwrap());
    assert_eq!(body, replayed);
    assert!(status.lock().unwrap().last_success.is_some());
    assert!(!status.lock().unwrap().pending);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn gauges_use_only_slots_and_closed_reasons() {
    let metrics = crate::metrics::Metrics::default();
    assert!(!metrics.render("all", "1").contains("audit_export"));
    let status = Status {
        pending: true,
        failure: Some("private".into()),
        ..Default::default()
    };
    metrics
        .audit
        .set(vec![Arc::new(Mutex::new(status))])
        .unwrap();
    let text = metrics.render("control", "1");
    assert!(text.contains("audit_export_pending{slot=\"1\"} 1"));
    assert!(text.contains("audit_export_failure{slot=\"1\",reason=\"other\"} 1"));
    assert!(!text.contains("private"));
}

#[tokio::test]
async fn otlp_requires_the_pinned_logs_address_and_credential() {
    let path = std::env::temp_dir().join(format!("audit-{}", Uuid::new_v4()));
    std::fs::write(&path, "fixture").unwrap();
    let mut dest = json!({"name":"logs","form":"otlp","address":"https://collector.example/v1/logs","credential":{"file":path}});
    let tls = OutboundTls::required();
    let mut https = dest.clone();
    https["form"] = json!("https");
    assert!(parse(https, &tls).await.is_ok());
    let unsupported =
        json!({"name":"logs","form":"syslog","address":"syslog://example.org","enterprise":32473});
    assert!(parse(unsupported, &tls).await.is_err());
    let parsed = parse(dest.clone(), &tls).await.unwrap();
    assert_eq!(
        parsed.slots[0].stream.definition,
        json!(["otlp", "https://collector.example/v1/logs", null]).to_string()
    );
    dest["credential"] = Value::Null;
    assert!(parse(dest, &tls).await.is_err());
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn otlp_partial_reports_a_gap_and_does_not_replay_accepted_records() {
    use munarium_matrix_store::{journal::JournalRecord, MatrixStore};
    let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
    let store = MatrixStore::connect(&url, 4).await.unwrap();
    store.migrate().await.unwrap();
    let (listener, tls, trust) = receiver("127.0.0.1").await;
    let tenant = Uuid::new_v4().to_string();
    let path = std::env::temp_dir().join(format!("audit-{tenant}"));
    std::fs::write(&path, "fixture").unwrap();
    let export=parse(json!({"name":tenant,"form":"otlp","address":format!("https://{}/audit",listener.local_addr().unwrap()),
        "credential":{"file":path},"tenants":[tenant]}),&trust).await.unwrap();
    let status = Mutex::default();
    let pool = store.pool();
    let slot = &export.slots[0];
    slot.step(pool, &export.client, &status).await.unwrap();
    for n in 1..=2 {
        store
            .journal(&tenant, JournalRecord::new("sync", "ok").rows(n))
            .await
            .unwrap();
    }
    // Simulate a crash while the first sender holds the lock.
    assert!(slot.stream.prepare(pool).await.unwrap().unwrap().0.pending);
    let first = slot.stream.claim(pool).await.unwrap().unwrap();
    assert!(slot.stream.claim(pool).await.unwrap().is_none());
    let frozen = first.bytes.clone();
    drop(first);
    let mut previous = Value::String("0".repeat(64));
    for n in 1..=2 {
        if n == 2 {
            let (result, failed) = timeout(Duration::from_secs(10), async {
                tokio::join!(
                    slot.step(pool, &export.client, &status),
                    receive(
                        &listener,
                        &tls,
                        "fixture",
                        "HTTP/1.1 503 Retry\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                )
            })
            .await
            .unwrap();
            assert!(!result.unwrap());
            assert_eq!(
                status.lock().unwrap().failure.as_deref(),
                Some("receiver_rejected")
            );
            sleep(Duration::from_millis(2100)).await;
            let retry = slot.stream.claim(pool).await.unwrap().unwrap();
            assert_eq!(failed, retry.bytes);
            drop(retry);
        }
        let body = r#"{"partialSuccess":{"rejectedLogRecords":"1"}}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (result, request) = timeout(Duration::from_secs(10), async {
            tokio::join!(
                slot.step(pool, &export.client, &status),
                receive(&listener, &tls, "fixture", &reply)
            )
        })
        .await
        .unwrap();
        assert!(!result.unwrap());
        let mut doc: Value = serde_json::from_slice(&request).unwrap();
        let scope = &mut doc["resourceLogs"][0]["scopeLogs"][0];
        let logs = scope["logRecords"].as_array().unwrap();
        let first: Value =
            serde_json::from_str(logs[0]["body"]["stringValue"].as_str().unwrap()).unwrap();
        if n == 1 {
            assert_eq!(request, frozen);
            assert_eq!(logs.len(), 2);
            assert_eq!(first["source"], "journal");
        } else {
            assert_eq!(logs.len(), 1);
            assert_eq!(first["gap"], "receiver_rejected");
            assert_eq!(first["count"], 1);
        }
        let attrs = &mut scope["scope"]["attributes"];
        assert_eq!(attrs[0]["value"]["intValue"], n.to_string());
        assert_eq!(attrs[1]["value"]["stringValue"], previous);
        previous = attrs[2]["value"]["stringValue"].take();
        attrs[2]["value"]["stringValue"] = json!("0".repeat(64));
        use sha2::{Digest, Sha256};
        assert_eq!(previous, hex::encode(Sha256::digest(doc.to_string())));
        assert!(status.lock().unwrap().last_success.is_none());
        assert_eq!(
            status.lock().unwrap().failure.as_deref(),
            Some("receiver_rejected")
        );
        // A 503 followed by a wholly rejected gap gets two seconds plus jitter.
        sleep(Duration::from_millis(3100)).await;
    }
    assert!(!slot.stream.prepare(pool).await.unwrap().unwrap().0.pending);
    store
        .journal(&tenant, JournalRecord::new("verify", "ok"))
        .await
        .unwrap();
    let (result, _) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            slot.step(pool, &export.client, &status),
            receive(
                &listener,
                &tls,
                "fixture",
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
            )
        )
    })
    .await
    .unwrap();
    assert!(result.unwrap());
    assert!(status.lock().unwrap().last_success.is_some());
    assert!(status.lock().unwrap().failure.is_none());
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn otlp_requires_an_unambiguous_success_response() {
    let (listener, tls, trust) = receiver("127.0.0.1").await;
    let path = std::env::temp_dir().join(format!("audit-{}", Uuid::new_v4()));
    std::fs::write(&path, "fixture").unwrap();
    let export=parse(json!({"name":"logs","form":"otlp","address":format!("https://{}/audit",listener.local_addr().unwrap()),"credential":{"file":path}}),&trust).await.unwrap();
    let large = " ".repeat(65537);
    for (status, body, expected) in [
        (200, "{}", Ok(0)),
        (
            200,
            r#"{"partialSuccess":{"rejectedLogRecords":"0","errorMessage":"warning"}}"#,
            Ok(0),
        ),
        (
            200,
            r#"{"partial_success":{"rejected_log_records":2}}"#,
            Ok(2),
        ),
        (
            200,
            r#"{"partialSuccess":{"rejectedLogRecords":1,"rejected_log_records":2}}"#,
            Err("response"),
        ),
        (
            200,
            r#"{"partialSuccess":{"rejectedLogRecords":-1}}"#,
            Err("response"),
        ),
        (200, r#"{"partialSuccess":{"unknown":1}}"#, Err("response")),
        (200, "", Err("response")),
        (200, large.as_str(), Err("response")),
        (201, "{}", Err("response")),
        (307, "{}", Err("redirect")),
    ] {
        let reply = format!(
            "HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (result, _) = timeout(Duration::from_secs(10), async {
            let mut wait = None;
            tokio::join!(
                deliver(&export.client, &export.slots[0], b"example", &mut wait),
                receive(&listener, &tls, "fixture", &reply)
            )
        })
        .await
        .unwrap();
        assert_eq!(result, expected);
    }
    std::fs::remove_file(path).unwrap();
}
