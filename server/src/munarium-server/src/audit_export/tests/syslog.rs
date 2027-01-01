// SPDX-License-Identifier: Apache-2.0
use super::*;

async fn parse_syslog(dest: &Value, policy: &OutboundPolicy) -> Result<Export, &'static str> {
    let file = json!({"version":1,"destinations":[dest]});
    Export::parse(&serde_json::to_vec(&file).unwrap(), policy).await
}

#[tokio::test]
async fn syslog_form_pins_with_enterprise_and_without_bearer() {
    let dest = json!({"name":"logs","form":"syslog","address":"syslog://logs.example:6514",
        "enterprise":32473});
    let policy = OutboundPolicy::plaintext_allowed();
    let cfg = parse_syslog(&dest, &policy).await.unwrap();
    let slot = &cfg.destinations[0];
    let pin = json!(["syslog", "syslog://logs.example:6514", null, null, 32473]);
    assert_eq!(
        slot.definition,
        hex::encode(Sha256::digest(pin.to_string()))
    );
    let mut missing = dest.clone();
    missing.as_object_mut().unwrap().remove("enterprise");
    assert!(parse_syslog(&missing, &policy).await.is_err());
    for (key, value) in [
        ("address", json!("http://127.0.0.1:6514")),
        ("address", json!("https://logs.example")),
        ("address", json!("syslog://user@logs.example")),
        ("address", json!("syslog://logs.example:0")),
        ("address", json!("syslog://logs.example/path")),
        ("address", json!("syslog://logs.example?secret")),
        ("address", json!("syslog://logs.example#part")),
        ("enterprise", json!(0)),
        ("enterprise", json!(4294967295_u64)),
        ("enterprise", json!(10000000000_u64)),
        ("enterprise", Value::Null),
        ("credential", json!({"env":"UNUSED"})),
        ("client_certificate", json!("absent")),
        ("client_key", Value::Null),
        ("credential", Value::Null),
    ] {
        let mut bad = dest.clone();
        bad[key] = value;
        assert!(parse_syslog(&bad, &policy).await.is_err(), "{key}");
    }
    let http = json!({"name":"logs","form":"https","address":"https://logs.example"});
    assert!(parse_syslog(&http, &policy).await.is_err());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credential");
    tokio::fs::write(&path, "test-marker").await.unwrap();
    for form in ["https", "otlp"] {
        let mut http = json!({"name":"logs","form":form,"address":"https://logs.example",
            "credential":{"file":path}});
        let old = parse_syslog(&http, &policy).await.unwrap();
        let pin = json!([form, "https://logs.example/", null, null]);
        assert_eq!(
            old.destinations[0].definition,
            hex::encode(Sha256::digest(pin.to_string()))
        );
        http["enterprise"] = json!(32473);
        assert!(parse_syslog(&http, &policy).await.is_err());
    }
    let mut other = dest.clone();
    other["address"] = json!("syslog://LOGS.example");
    assert_eq!(
        slot.definition,
        parse_syslog(&other, &policy).await.unwrap().destinations[0].definition
    );
    other["enterprise"] = json!(1234);
    assert_ne!(
        slot.definition,
        parse_syslog(&other, &policy).await.unwrap().destinations[0].definition
    );
    let monitor = Monitor::default();
    assert!(monitor.0.set(cfg.destinations).is_ok());
    assert!(monitor
        .samples()
        .iter()
        .any(|s| s.0 == "munarium_audit_export_last_write_seconds"));
    assert!(monitor
        .samples()
        .iter()
        .any(|s| s.0 == "munarium_audit_export_last_success_seconds" && s.2 == "0"));
    assert!(monitor.health().contains("written"));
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

use crate::test_support::certs::LeafFault;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::{rustls, TlsAcceptor};

fn receiver(pki: &RunPki, fault: LeafFault, client: Option<&rcgen::Certificate>) -> TlsAcceptor {
    let leaf = pki.leaf(fault);
    let builder = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap();
    let builder = match client {
        Some(cert) => {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(cert.der().clone()).unwrap();
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots),
                Arc::new(rustls::crypto::ring::default_provider()),
            )
            .build()
            .unwrap();
            builder.with_client_cert_verifier(verifier)
        }
        None => builder.with_no_client_auth(),
    };
    let key = leaf.private_key();
    TlsAcceptor::from(Arc::new(builder.with_single_cert(leaf.chain, key).unwrap()))
}

fn destination(listener: &TcpListener) -> Value {
    json!({"name":"logs", "form":"syslog", "enterprise":32473,
           "address":format!("syslog://{}",listener.local_addr().unwrap())})
}

async fn read_batch(listener: &TcpListener, acceptor: TlsAcceptor) -> Vec<u8> {
    let mut stream = acceptor
        .accept(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    let mut data = vec![];
    stream.read_to_end(&mut data).await.unwrap();
    stream.shutdown().await.unwrap();
    data
}

#[tokio::test]
async fn syslog_verifies_name_roots_and_rotated_client_files() {
    tokio::time::timeout(Duration::from_secs(20), verify_tls())
        .await
        .unwrap();
}

async fn verify_tls() {
    let pki = RunPki::generate();
    let policy = OutboundPolicy::required()
        .with_bundle_pem(pki.ca_pem().as_bytes())
        .unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut dest = destination(&socket);
    let cfg = parse_syslog(&dest, &policy).await.unwrap();
    let (batch, _) = encode(Form::Https, 1, &"0".repeat(64), &[json!({"version":1})]);
    let bytes = batch.as_slice();
    for fault in [
        LeafFault::WrongName,
        LeafFault::Untrusted,
        LeafFault::Expired,
    ] {
        let acceptor = receiver(&pki, fault, None);
        let (result, accepted) =
            tokio::join!(send(&cfg.client, &cfg.destinations[0].dest, bytes), async {
                acceptor.accept(socket.accept().await.unwrap().0).await
            });
        assert_eq!(result, Err("tls"));
        assert!(accepted.is_err());
    }
    let dir = tempfile::tempdir().unwrap();
    let cert_file = dir.path().join("client.crt");
    let key_file = dir.path().join("client.key");
    let client = rcgen::generate_simple_self_signed(vec!["client.example".into()]).unwrap();
    tokio::fs::write(&cert_file, client.cert.pem())
        .await
        .unwrap();
    tokio::fs::write(&key_file, client.signing_key.serialize_pem())
        .await
        .unwrap();
    dest["client_certificate"] = json!(cert_file);
    dest["client_key"] = json!(key_file);
    let cfg = parse_syslog(&dest, &policy).await.unwrap();
    let remote = &cfg.destinations[0].dest;
    let (result, data) = tokio::join!(
        send(&cfg.client, remote, bytes),
        read_batch(&socket, receiver(&pki, LeafFault::None, Some(&client.cert))),
    );
    assert_eq!(result, Ok(0));
    let doc = reassemble(&data, 1, &"0".repeat(64));
    assert_eq!(serde_json::to_vec(&doc).unwrap(), bytes);
    tokio::fs::write(&key_file, "invalid").await.unwrap();
    assert_eq!(send(&cfg.client, remote, bytes).await, Err("credential"));
    assert!(parse_syslog(&dest, &policy).await.is_err());
}

#[tokio::test]
async fn syslog_replays_the_whole_batch_after_disconnect_and_retention() {
    let Some(pool) = database().await else { return };
    tokio::time::timeout(Duration::from_secs(90), replay(&pool))
        .await
        .unwrap();
    cleanup(pool).await;
}

async fn replay(pool: &PgPool) {
    let pki = RunPki::generate();
    let policy = OutboundPolicy::required()
        .with_bundle_pem(pki.ca_pem().as_bytes())
        .unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dest = destination(&socket);
    let cfg = parse_syslog(&dest, &policy).await.unwrap();
    let slot = &cfg.destinations[0];
    assert!(!prepare(pool, slot, &slot.definition).await.unwrap());
    let tenant = "東京\r\n<134>1 ]\"\\\u{7f} λ";
    let mut c = pool.acquire().await.unwrap();
    for _ in 0..40 {
        insert(&mut c, tenant, 201).await;
    }
    eligible(pool).await;
    assert!(prepare(pool, slot, &slot.definition).await.unwrap());
    let stored = pending(pool).await;
    assert!(stored.len() > 2048);
    let first: Value = serde_json::from_slice(&stored).unwrap();
    assert_eq!(first["records"].as_array().unwrap().len(), 40);
    assert_eq!(first["records"][0]["tenant"], tenant);
    assert!(!first.to_string().contains("marker"));
    let wrong = receiver(&pki, LeafFault::WrongName, None);
    let (failed, handshake) =
        tokio::join!(tick(pool, slot, &slot.definition, &cfg.client), async {
            wrong.accept(socket.accept().await.unwrap().0).await
        });
    assert!(!failed.unwrap());
    assert!(handshake.is_err());
    assert_eq!(pending(pool).await, stored);
    assert!(slot.update(|s| s.last_success.is_none() && s.failure == "tls"));
    expire_pause(pool, 1).await;
    let replica = parse_syslog(&dest, &policy).await.unwrap();
    let other = &replica.destinations[0];
    let mut prefix = [0; 96];
    let interrupt = async {
        // Keep the TLS handshake open while the sender holds the row lock.
        let (tcp, _) = socket.accept().await.unwrap();
        assert!(!tick(pool, other, &other.definition, &replica.client)
            .await
            .unwrap());
        // A send lock may not delay a later source delete or expiry.
        insert(&mut c, tenant, 202).await;
        delete_interactions(&mut c, tenant).await;
        age_events(pool).await;
        assert!(sweep(pool).await.unwrap() > 0);
        let mut stream = receiver(&pki, LeafFault::None, None)
            .accept(tcp)
            .await
            .unwrap();
        stream.read_exact(&mut prefix).await.unwrap();
        drop(stream);
    };
    let (result, ()) = tokio::join!(tick(pool, slot, &slot.definition, &cfg.client), interrupt);
    assert!(!result.unwrap());
    assert_eq!(pending(pool).await, stored);
    assert!(slot.update(|s| s.last_success.is_none() && s.failure == "network"));
    drop(cfg);
    age_registrations(pool).await;
    expire_pause(pool, 2).await;
    let (result, received) = tokio::join!(
        tick(pool, other, &other.definition, &replica.client),
        read_batch(&socket, receiver(&pki, LeafFault::None, None)),
    );
    assert!(result.unwrap());
    assert_eq!(&received[..prefix.len()], prefix);
    assert_eq!(reassemble(&received, 1, &"0".repeat(64)), first);
    assert_eq!(serde_json::to_vec(&first).unwrap(), stored);
    assert!(other.update(|s| s.last_success.is_some() && !s.pending));
    eligible(pool).await;
    assert!(prepare(pool, other, &other.definition).await.unwrap());
    let (result, second) = tokio::join!(
        tick(pool, other, &other.definition, &replica.client),
        read_batch(&socket, receiver(&pki, LeafFault::None, None)),
    );
    assert!(result.unwrap());
    let next = reassemble(&second, 2, first["hash"].as_str().unwrap());
    assert_eq!(next["records"][0]["gap"], "retention");
    assert_eq!(next["records"][0]["count"], 1);
    assert_eq!(next["records"][1]["gap"], "capture_off");
    drop(c);
}

#[test]
fn syslog_frames_repeat_and_reassemble() {
    let previous = "a".repeat(64);
    let tenant = "\r\n<134>1 \"\\]\u{7f}日本語".repeat(10);
    let record = json!({"tenant":tenant,"at":"2026-12-31T23:59:59.123456Z"});
    let (document, _) = encode(Form::Https, 19, &previous, &vec![record; 128]);
    let make = || crate::audit_export::syslog::frames(&document, 32473).unwrap();
    let bytes = make();
    assert_eq!(bytes, make());
    assert_eq!(
        serde_json::to_vec(&reassemble(&bytes, 19, &previous)).unwrap(),
        document
    );
    let longest = crate::audit_export::syslog::frames(&document, 4294967294).unwrap();
    assert!(std::str::from_utf8(&longest)
        .unwrap()
        .contains("[munarium@4294967294 "));
}

#[tokio::test]
async fn syslog_close_wait_counts_silence_as_sent() {
    let pki = RunPki::generate();
    let policy = OutboundPolicy::required()
        .with_bundle_pem(pki.ca_pem().as_bytes())
        .unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = parse_syslog(&destination(&socket), &policy).await.unwrap();
    let (document, _) = encode(Form::Https, 1, &"0".repeat(64), &[json!({"version":1})]);
    let silent = async {
        let mut stream = receiver(&pki, LeafFault::None, None)
            .accept(socket.accept().await.unwrap().0)
            .await
            .unwrap();
        let mut data = vec![];
        stream.read_to_end(&mut data).await.unwrap();
        // Keep the receiver open through the sender's return.
        (stream, data)
    };
    let (result, (_stream, data)) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            send(&cfg.client, &cfg.destinations[0].dest, &document),
            silent
        )
    })
    .await
    .unwrap();
    assert_eq!(result, Ok(0));
    assert_eq!(
        serde_json::to_vec(&reassemble(&data, 1, &"0".repeat(64))).unwrap(),
        document
    );
}
