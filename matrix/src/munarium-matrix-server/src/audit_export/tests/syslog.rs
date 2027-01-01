// SPDX-License-Identifier: Apache-2.0
use super::*;
use sha2::{Digest, Sha256};

fn destination(address: &str) -> Value {
    json!({"name":"audit","address":address,"form":"syslog","enterprise":32473})
}

#[tokio::test]
async fn syslog_requires_tls_and_a_pinned_enterprise_without_bearer() {
    let policy = OutboundTls::optional();
    let mut dest = destination("syslog://EXAMPLE.org");
    let export = parse(dest.clone(), &policy).await.unwrap();
    assert_eq!(
        export.slots[0].stream.definition,
        json!(["syslog", "syslog://example.org:6514", null, 32473]).to_string()
    );
    let path = std::env::temp_dir().join(format!("audit-{}", Uuid::new_v4()));
    std::fs::write(&path, "test-key\n").unwrap();
    let config = json!({"version":1,"destinations":[
        {"name":"json","address":"https://example.org/in","form":"https","credential":{"file":path}},
        {"name":"logs","address":"https://example.org/v1/logs","form":"otlp","credential":{"file":path}},
        dest
    ]});
    let mixed = Export::parse(config.to_string().as_bytes(), &policy)
        .await
        .unwrap();
    assert_eq!(mixed.slots.len(), 3);
    assert_eq!(
        mixed.slots[2].stream.definition,
        export.slots[0].stream.definition
    );
    for key in ["enterprise", "client_key", "client_certificate"] {
        let mut bad = config.clone();
        bad["destinations"][0][key] = if key == "enterprise" {
            json!(32473)
        } else {
            json!("file")
        };
        assert!(Export::parse(bad.to_string().as_bytes(), &policy)
            .await
            .is_err());
    }
    std::fs::remove_file(path).unwrap();
    for (key, value) in [
        ("credential", Value::Null),
        ("credential", json!({"env":"TEST_JOURNAL_KEY"})),
        ("client_key", json!("key")),
        ("client_certificate", json!("cert")),
        ("enterprise", json!(0)),
        ("enterprise", json!(4294967295u32)),
        ("enterprise", Value::Null),
        ("address", json!("http://127.0.0.1")),
        ("address", json!("syslog://host:0")),
        ("address", json!("syslog://user@host")),
        ("address", json!("syslog://host/path")),
        ("address", json!("syslog://host?query")),
        ("address", json!("syslog://host#fragment")),
    ] {
        let mut bad = dest.clone();
        bad[key] = value;
        assert!(parse(bad, &policy).await.is_err(), "{key}");
    }
    for n in [1, 4294967294u32] {
        dest["enterprise"] = json!(n);
        assert!(parse(dest.clone(), &policy).await.is_ok());
    }
    dest.as_object_mut().unwrap().remove("enterprise");
    assert!(parse(dest, &policy).await.is_err());
}
fn reassemble(bytes: &[u8], number: i64, previous: &str) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut input = bytes;
    let mut parts = vec![];
    let mut document = vec![];
    while !input.is_empty() {
        let prefix = input.iter().position(|b| *b == b' ').unwrap();
        let size = std::str::from_utf8(&input[..prefix])
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert!(size <= 2048);
        assert_eq!(input[..prefix], *size.to_string().as_bytes());
        let (frame, rest) = input[prefix + 1..].split_at(size);
        input = rest;
        assert!(frame.iter().all(|b| b.is_ascii_graphic() || *b == b' '));
        let (header, body) = std::str::from_utf8(frame)
            .unwrap()
            .split_once("] ")
            .unwrap();
        parts.push(header);
        let decoded = STANDARD.decode(body).unwrap();
        if !rest.is_empty() {
            assert_eq!(decoded.len(), 1200);
        }
        document.extend(decoded);
    }
    let doc: Value = serde_json::from_slice(&document).unwrap();
    let hash = doc["hash"].as_str().unwrap();
    assert_eq!(doc["number"], number);
    assert_eq!(doc["previous"], previous);
    let zeroed = std::str::from_utf8(&document)
        .unwrap()
        .replacen(hash, &"0".repeat(64), 1);
    assert_eq!(hex::encode(Sha256::digest(zeroed)), hash);
    let time = doc["records"][0]["at"]
        .as_str()
        .map(|at| {
            at.parse::<DateTime<Utc>>()
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
        })
        .unwrap_or_else(|| "-".into());
    for (i, header) in parts.iter().enumerate() {
        assert_eq!(
            *header,
            format!(
                r#"<134>1 {time} - munarium - audit [munarium@32473 number="{number}" position="{}" total="{}" previous="{previous}" hash="{hash}""#,
                i + 1,
                parts.len()
            )
        );
    }
    doc
}

fn document(records: Value) -> Vec<u8> {
    let mut batch = json!({"number":1,"version":1,"previous":"0".repeat(64),"hash":"0".repeat(64),"records":records});
    batch["hash"] = json!(hex::encode(Sha256::digest(batch.to_string())));
    serde_json::to_vec(&batch).unwrap()
}

#[test]
fn frames_round_trip_foreign_text_and_control_bytes() {
    let record = json!({"at":"2026-12-31T19:00:00.123456Z","tenant":"\r\n<134>1 \\]\"\u{7f}日本語".repeat(10)});
    let bytes = document(json!(vec![record; 128]));
    let make = || crate::audit_export::syslog::frames(&bytes, 32473).unwrap();
    let frames = make();
    assert_eq!(frames, make());
    assert_eq!(
        serde_json::to_vec(&reassemble(&frames, 1, &"0".repeat(64))).unwrap(),
        bytes
    );
    let absent = document(json!([{}]));
    assert_eq!(
        serde_json::to_vec(&reassemble(
            &crate::audit_export::syslog::frames(&absent, 32473).unwrap(),
            1,
            &"0".repeat(64)
        ))
        .unwrap(),
        absent
    );
}

#[tokio::test]
async fn tls_rejects_unknown_roots_and_wrong_server_names() {
    for name in ["127.0.0.1", "localhost"] {
        let (socket, tls, trust) = receiver(name).await;
        let policy = if name == "localhost" {
            trust
        } else {
            OutboundTls::required()
        };
        let slot = parse(
            destination(&format!("syslog://{}", socket.local_addr().unwrap())),
            &policy,
        )
        .await
        .unwrap();
        let bytes = document(json!([{}]));
        let mut wait = None;
        let (result, peer) = timeout(Duration::from_secs(8), async {
            tokio::join!(
                deliver(&slot.client, &slot.slots[0], &bytes, &mut wait),
                async { tls.accept(socket.accept().await.unwrap().0).await }
            )
        })
        .await
        .unwrap();
        assert_eq!(result, Err("tls"));
        assert!(peer.is_err());
    }
}

#[tokio::test]
async fn mutual_tls_reads_the_client_pair_on_each_attempt() {
    let server = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let trust = OutboundTls::required()
        .with_ca_bundle_pem("fixture", server.cert.pem().as_bytes())
        .unwrap();
    let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca = ca.self_signed(&ca_key).unwrap();
    let client_key = rcgen::KeyPair::generate().unwrap();
    let mut client = rcgen::CertificateParams::new(vec!["client.example".into()]).unwrap();
    client.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
    let client = client.signed_by(&client_key, &ca, &ca_key).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        crypto.clone(),
    )
    .build()
    .unwrap();
    let server_key = rustls::pki_types::PrivatePkcs8KeyDer::from(server.key_pair.serialize_der());
    let config = rustls::ServerConfig::builder_with_provider(crypto)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![server.cert.der().clone()], server_key.into())
        .unwrap();
    let tls = TlsAcceptor::from(Arc::new(config));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut dest = destination(&format!("syslog://{}", socket.local_addr().unwrap()));
    let cert = std::env::temp_dir().join(format!("audit-{}.crt", Uuid::new_v4()));
    let key = cert.with_extension("key");
    std::fs::write(&cert, client.pem()).unwrap();
    std::fs::write(&key, client_key.serialize_pem()).unwrap();
    dest["client_certificate"] = json!(cert);
    dest["client_key"] = json!(key);
    let export = parse(dest.clone(), &trust).await.unwrap();
    let bytes = document(json!([{}]));
    let mut wait = None;
    let receive = async {
        let mut stream = tls.accept(socket.accept().await.unwrap().0).await.unwrap();
        let mut frames = vec![];
        stream.read_to_end(&mut frames).await.unwrap();
        stream.shutdown().await.unwrap();
        frames
    };
    let (result, frames) = timeout(Duration::from_secs(8), async {
        tokio::join!(
            deliver(&export.client, &export.slots[0], &bytes, &mut wait),
            receive
        )
    })
    .await
    .unwrap();
    assert_eq!(result, Ok(0));
    assert_eq!(
        serde_json::to_vec(&reassemble(&frames, 1, &"0".repeat(64))).unwrap(),
        bytes
    );
    std::fs::write(
        &key,
        format!("{}{}", client_key.serialize_pem(), " ".repeat(65536)),
    )
    .unwrap();
    assert!(parse(dest, &trust).await.is_err());
    assert_eq!(
        deliver(&export.client, &export.slots[0], &bytes, &mut wait).await,
        Err("credential")
    );
    std::fs::remove_file(cert).unwrap();
    std::fs::remove_file(key).unwrap();
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn syslog_broken_frame_restarts_from_the_first_octet_on_another_replica() {
    use munarium_matrix_store::{journal::JournalRecord, MatrixStore};
    let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
    let store = MatrixStore::connect(&url, 5).await.unwrap();
    store.migrate().await.unwrap();
    let (socket, tls, trust) = receiver("127.0.0.1").await;
    let tenant = Uuid::new_v4().to_string();
    let dest = json!({"name":tenant,"address":format!("syslog://{}",socket.local_addr().unwrap()),
        "form":"syslog","enterprise":32473,"tenants":[tenant]});
    let original = parse(dest.clone(), &trust).await.unwrap();
    let replica = parse(dest, &trust).await.unwrap();
    let pool = store.pool();
    let status = Mutex::default();
    let slot = &original.slots[0];
    slot.stream.prepare(pool).await.unwrap();
    for i in 0..24 {
        store
            .journal(&tenant, JournalRecord::new("verify", "ok").rows(i))
            .await
            .unwrap();
    }
    assert!(slot.stream.prepare(pool).await.unwrap().unwrap().0.pending);
    let pending = slot.stream.claim(pool).await.unwrap().unwrap();
    let bytes = pending.bytes.clone();
    drop(pending);
    let broken = async {
        let mut stream = tls.accept(socket.accept().await.unwrap().0).await.unwrap();
        let mut prefix = [0; 123];
        stream.read_exact(&mut prefix).await.unwrap();
        assert!(replica.slots[0].stream.claim(pool).await.unwrap().is_none());
        drop(stream);
        prefix
    };
    let (result, prefix) = timeout(Duration::from_secs(10), async {
        tokio::join!(slot.step(pool, &original.client, &status), broken)
    })
    .await
    .unwrap();
    assert!(!result.unwrap());
    assert!(status.lock().unwrap().pending);
    drop(original);

    // With the first batch still pending, simulate 31 days offline. The
    // journal can discard all rows. Only the unread event counts as lost.
    let missed = store
        .journal(&tenant, JournalRecord::new("verify", "ok"))
        .await
        .unwrap();
    let aged = sqlx::query("UPDATE matrix.audit_export_events SET indexed_at=now()-interval '31 days' WHERE tenant_id=$1 AND journal_id=$2")
        .bind(&tenant).bind(missed).execute(pool).await.unwrap();
    assert_eq!(aged.rows_affected(), 1);
    let removed = sqlx::query("DELETE FROM matrix.journal WHERE tenant_id=$1")
        .bind(&tenant)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(removed.rows_affected(), 25);
    assert!(sweep(pool).await.unwrap() >= 1);
    sleep(Duration::from_millis(2100)).await;
    let silent = async {
        let mut stream = tls.accept(socket.accept().await.unwrap().0).await.unwrap();
        let mut frames = vec![];
        stream.read_to_end(&mut frames).await.unwrap();
        (stream, frames)
    };
    let (result, (_open, frames)) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            replica.slots[0].step(pool, &replica.client, &status),
            silent
        )
    })
    .await
    .unwrap();
    assert!(result.unwrap());
    assert_eq!(prefix, frames[..prefix.len()]);
    let replay = reassemble(&frames, 1, &"0".repeat(64));
    assert_eq!(serde_json::to_vec(&replay).unwrap(), bytes);

    let receive_gap = async {
        let mut stream = tls.accept(socket.accept().await.unwrap().0).await.unwrap();
        let mut frames = vec![];
        stream.read_to_end(&mut frames).await.unwrap();
        stream.shutdown().await.unwrap();
        frames
    };
    let (result, frames) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            replica.slots[0].step(pool, &replica.client, &status),
            receive_gap
        )
    })
    .await
    .unwrap();
    assert!(result.unwrap());
    let next = reassemble(&frames, 2, replay["hash"].as_str().unwrap());
    let records = next["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["source"], "capture");
    assert_eq!(records[0]["gap"], "retention");
    assert_eq!(records[0]["count"], 1);
    let gauges = Gauges::default();
    let write = status.lock().unwrap().last_success.unwrap().timestamp();
    gauges
        .set(vec![
            (Form::Syslog, Arc::new(status)),
            (Form::Https, Arc::default()),
        ])
        .unwrap();
    let mut out = String::new();
    render(&gauges, &mut out);
    assert!(out.contains(&format!("last_write_seconds{{slot=\"1\"}} {write}")));
    assert!(out.contains("last_success_seconds{slot=\"1\"} 0"));
    assert!(!out.contains("last_write_seconds{slot=\"2\"}"));
}
