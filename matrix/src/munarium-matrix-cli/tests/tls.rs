// SPDX-License-Identifier: Apache-2.0
use munarium_matrix_client::{ClientError, MatrixClient};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

async fn serve_version(mut stream: impl AsyncRead + AsyncWrite + Unpin, redirect: Option<u16>) {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await.unwrap());
    }
    let response = if let Some(port) =
        redirect.filter(|_| request.starts_with(b"GET /redirect/version HTTP/1.1\r\n"))
    {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/version\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    } else {
        assert!(request.starts_with(b"GET /version HTTP/1.1\r\n"));
        let body = r#"{"version":"1.6.0","role":"all","target_server_version":"1.5.2","contract_version":"0.1.0","lockstep_ok":true}"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

async fn mxctl(url: String, bundle: Option<&Path>) -> Output {
    invoke(url, bundle, &["version"], None).await
}

async fn invoke(url: String, bundle: Option<&Path>, args: &[&str], token: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mxctl"));
    command
        .args(args)
        .env("MUNARIUM_MATRIX_URL", url)
        .env_remove("MUNARIUM_MATRIX_TOKEN")
        .env_remove("MUNARIUM_MATRIX_CA_BUNDLE_FILE");
    if let Some(path) = bundle {
        command.env("MUNARIUM_MATRIX_CA_BUNDLE_FILE", path);
    }
    if let Some(token) = token {
        command.env("MUNARIUM_MATRIX_TOKEN", token);
    }
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

fn private_ca() -> (TlsAcceptor, String) {
    munarium_matrix_adapter::install_crypto_provider();
    let mut root = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let root_key = rcgen::KeyPair::generate().unwrap();
    let root = root.self_signed(&root_key).unwrap();
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let mut leaf = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    leaf.distinguished_name
        .push(rcgen::DnType::CommonName, "localhost");
    leaf.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = leaf.signed_by(&leaf_key, &root, &root_key).unwrap();
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            leaf_key.serialize_der().try_into().unwrap(),
        )
        .unwrap();
    (TlsAcceptor::from(Arc::new(config)), root.pem())
}

#[tokio::test]
async fn private_ca_requires_bundle_and_matching_host() {
    let (acceptor, root) = private_ca();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let plaintext_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plaintext_port = plaintext_listener.local_addr().unwrap().port();
    let plaintext = tokio::spawn(async move {
        loop {
            let (socket, _) = plaintext_listener.accept().await.unwrap();
            tokio::spawn(serve_version(socket, None));
        }
    });
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(socket).await else {
                    return;
                };
                serve_version(tls, Some(plaintext_port)).await;
            });
        }
    });

    let directory = tempfile::tempdir().unwrap();
    let bundle = directory.path().join("ca.pem");
    std::fs::write(&bundle, root).unwrap();
    let url = format!("https://localhost:{port}");
    let wrong_host = format!("https://127.0.0.1:{port}");

    let untrusted = MatrixClient::new(&url, None).version().await;
    assert!(matches!(untrusted, Err(ClientError::Transport(_))));
    let trusted = MatrixClient::with_ca_bundle_file(&url, None, &bundle).unwrap();
    assert_eq!(trusted.version().await.unwrap().version, "1.6.0");
    let mismatched = MatrixClient::with_ca_bundle_file(&wrong_host, None, &bundle).unwrap();
    assert!(matches!(
        mismatched.version().await,
        Err(ClientError::Transport(_))
    ));

    let redirect =
        MatrixClient::with_ca_bundle_file(&format!("{url}/redirect"), None, &bundle).unwrap();
    assert!(matches!(
        redirect.version().await,
        Err(ClientError::Transport(_))
    ));
    let http = MatrixClient::new(&format!("http://127.0.0.1:{plaintext_port}"), None);
    assert_eq!(http.version().await.unwrap().version, "1.6.0");

    assert_eq!(mxctl(url.clone(), None).await.status.code(), Some(1));
    let trusted = mxctl(url, Some(&bundle)).await;
    assert!(
        trusted.status.success(),
        "{:?}",
        String::from_utf8_lossy(&trusted.stderr)
    );
    assert!(String::from_utf8_lossy(&trusted.stdout).contains("1.6.0"));
    assert_eq!(
        mxctl(wrong_host, Some(&bundle)).await.status.code(),
        Some(1)
    );
    server.abort();
    plaintext.abort();
}

struct Exchange<'a> {
    request: &'a str,
    status: &'a str,
    body: &'a str,
    yaml: Option<&'a str>,
    request_id: Option<&'a str>,
}

async fn serve_exchange(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    token: &'static str,
    exchange: Exchange<'static>,
) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut stream = acceptor.accept(socket).await.unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await.unwrap());
    }
    let header = String::from_utf8(request).unwrap();
    let (request_line, fields) = header.split_once("\r\n").unwrap();
    assert_eq!(request_line, format!("{} HTTP/1.1", exchange.request));
    let fields = fields
        .lines()
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(fields["authorization"], format!("Bearer {token}"));
    assert!(!fields.contains_key("x-munarium-console-session"));
    assert!(!fields.contains_key("x-munarium-operator-token"));
    assert_eq!(
        fields.get("x-munarium-request-id").copied(),
        exchange.request_id
    );
    if let Some(yaml) = exchange.yaml {
        assert_eq!(fields["content-type"], "text/yaml");
        let mut body = vec![0; fields["content-length"].parse().unwrap()];
        stream.read_exact(&mut body).await.unwrap();
        assert_eq!(body, yaml.as_bytes());
    }
    let body = exchange.body;
    let response = format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        exchange.status,
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    if let Err(error) = stream.shutdown().await {
        // Windows can report a reset during TLS close_notify after the CLI
        // has read the reply and closed. Request checks and the full write
        // must still succeed, and the caller checks the CLI result below.
        assert!(
            cfg!(windows) && error.kind() == std::io::ErrorKind::ConnectionReset,
            "closing fixture TLS stream: {error}"
        );
    }
}

#[tokio::test]
async fn fallback_commands_use_verified_https_and_preserve_outcomes() {
    let (acceptor, root) = private_ca();
    let directory = tempfile::tempdir().unwrap();
    let bundle = directory.path().join("ca.pem");
    std::fs::write(&bundle, root).unwrap();
    let fixture = directory.path().join("fixture.yaml");
    let yaml = include_str!("../../../fixtures/assets/valid/datasource.crm.yaml");
    std::fs::write(&fixture, yaml).unwrap();
    let fixture = fixture.to_str().unwrap();
    let exported = invoke(
        "https://localhost:1".into(),
        None,
        &["export", "-f", fixture],
        None,
    )
    .await;
    assert_eq!(exported.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(exported.stdout).unwrap().trim_end(),
        format!(
            "{}  fixture.yaml",
            munarium_matrix_core::artifact_hash(yaml.as_bytes())
        )
    );
    let arguments: &[(&[&str], &str, &str)] = &[
        (&["ready"], "GET /readyz", r#"{"ok":true}"#),
        (
            &["probe", "crm"],
            "POST /v1/datasources/crm/probe",
            r#"{"source":"crm","reachable":true,"breaker":"closed"}"#,
        ),
        (
            &["introspect", "crm"],
            "POST /v1/datasources/crm/introspect",
            r#"{"source":"crm","posture":{"ok":true,"principal":"reader"}}"#,
        ),
        (
            &["introspect", "crm", "--draft"],
            "POST /v1/datasources/crm/introspect?draft=contract",
            r#"{"source":"crm","posture":{"ok":true,"principal":"reader"},"draft_contract_yaml":"kind: QueryContract\n"}"#,
        ),
        (&["queues"], "GET /v1/reports/queues", r#"{"queues":[]}"#),
        (
            &["reports", "queues"],
            "GET /v1/reports/queues",
            r#"{"queues":[]}"#,
        ),
        (
            &["reports", "activity", "--hours", "8"],
            "GET /v1/reports/activity?hours=8",
            r#"{"hours":8,"kinds":[]}"#,
        ),
        (
            &["reports", "refusals", "--hours", "7"],
            "GET /v1/reports/refusals?hours=7",
            r#"{"hours":7,"refusals":[]}"#,
        ),
        (
            &["reports", "budgets"],
            "GET /v1/reports/budgets",
            r#"{"sources":[]}"#,
        ),
        (
            &["reports", "sync-runs", "--source", "crm", "--limit", "2"],
            "GET /v1/reports/sync-runs?source=crm&limit=2",
            r#"{"runs":[]}"#,
        ),
        (
            &["reports", "checkpoints", "--source", "crm"],
            "GET /v1/reports/checkpoints?source=crm",
            r#"{"checkpoints":[]}"#,
        ),
        (
            &["reports", "verifications"],
            "GET /v1/reports/verifications",
            r#"{"verifications":[]}"#,
        ),
        (
            &["reports", "drift"],
            "GET /v1/reports/drift",
            r#"{"assets":[]}"#,
        ),
        (
            &[
                "jobs",
                "list",
                "--queue",
                "sync",
                "--kind",
                "sync",
                "--state",
                "queued",
                "--source",
                "crm",
                "--cursor",
                "next+page",
                "--limit",
                "4",
            ],
            "GET /v1/jobs?queue=sync&kind=sync&state=queued&source=crm&cursor=next%2Bpage&limit=4",
            r#"{"jobs":[],"next_cursor":"token"}"#,
        ),
        (
            &["jobs", "get", "job-1"],
            "GET /v1/jobs/job-1",
            r#"{"id":"job-1","queue":"sync","kind":"sync","target":"crm","entity":"","state":"done","attempts":1,"created_at":"","updated_at":"","scheduled_at":"","age_seconds":0}"#,
        ),
        (
            &["config"],
            "GET /v1/config/effective",
            r#"{"settings":[],"secret_references":[],"ambient_credentials":[],"warnings":[]}"#,
        ),
        (
            &["whoami"],
            "GET /v1/whoami",
            r#"{"tenant":"one","roles":["mgmt"],"operator":false,"actor":"one:mgmt","via":"api"}"#,
        ),
        (
            &["document-status", "files", "--item-id", "a/b"],
            "GET /v1/document-sources/files/status?itemId=a%2Fb",
            r#"{"assetRef":"files@1","itemId":"a/b","serverPath":"a/b"}"#,
        ),
        (
            &["document-skips", "files", "--after", "one", "--limit", "2"],
            "GET /v1/document-sources/files/skips?limit=2&after=one",
            r#"{"items":[],"next":"two"}"#,
        ),
        (
            &["journal", "--json", "--kind", "apply"],
            "GET /v1/journal?limit=20&kind=apply",
            r#"{"entries":[]}"#,
        ),
        (
            &[
                "journal", "--json", "--from", "2026-12-07T00:00:00Z", "--to",
                "2026-12-08T00:00:00Z", "--asset", "crm@1", "--request-id", "r1",
                "--cursor", "last.page", "--refusals", "--limit", "1",
            ],
            "GET /v1/journal?limit=1&refusals=true&from=2026-12-07T00%3A00%3A00Z&to=2026-12-08T00%3A00%3A00Z&asset=crm%401&request_id=r1&cursor=last.page",
            r#"{"entries":[],"next_before":"next.page"}"#,
        ),
        (
            &["journal", "--cursor", "last.page"],
            "GET /v1/journal?limit=20&cursor=last.page",
            r#"{"entries":[],"next_before":"next.page"}"#,
        ),
        (
            &["verify-view", "shared", "--kind", "dataviews"],
            "POST /v1/dataviews/shared/verify",
            r#"{"contract":"shared","passed":0,"failed":0}"#,
        ),
        (
            &["verify-view", "shared", "--kind", "metricviews"],
            "POST /v1/metricviews/shared/verify",
            r#"{"contract":"shared","passed":0,"failed":0}"#,
        ),
    ];
    for &(args, request, body) in arguments {
        let output = exchange_command(
            &acceptor,
            &bundle,
            args,
            "fixture-token",
            Exchange {
                request,
                body,
                status: "200 OK",
                yaml: None,
                request_id: None,
            },
        )
        .await;
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        if args == ["introspect", "crm", "--draft"] {
            assert_eq!(output.stdout, b"kind: QueryContract\n");
        }
        if args[0] == "journal" && args.contains(&"--cursor") {
            if args.contains(&"--json") {
                let page: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(page["next_before"], "next.page");
            } else {
                assert_eq!(output.stdout, b"Next page: --cursor next.page\n");
            }
        }
    }
    let apply = exchange_command(
        &acceptor,
        &bundle,
        &["apply", "-f", fixture, "--request-id", "decision-42"],
        "fixture-token",
        Exchange {
            request: "POST /v1/assets",
            status: "200 OK",
            yaml: Some(yaml),
            request_id: Some("decision-42"),
            body: r#"{"kind":"DataSource","asset_ref":"crm@1","unchanged":true}"#,
        },
    )
    .await;
    assert_eq!(
        apply.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    let validation = exchange_command(
        &acceptor,
        &bundle,
        &["validate", "-f", fixture, "--remote"],
        "fixture-token",
        Exchange {
            request: "POST /v1/assets/validate",
            status: "200 OK",
            body: r#"{"valid":false,"findings":[{"code":"contract.no-statement","path":"spec.statement","message":"missing","line":12}]}"#,
            yaml: Some(yaml),
            request_id: None,
        },
    )
    .await;
    assert_eq!(validation.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&validation.stdout).contains("line 12 spec.statement"));
    let refused = exchange_command(
        &acceptor, &bundle, &["jobs", "get", "foreign-job"], "tenant-a",
        Exchange { request: "GET /v1/jobs/foreign-job", status: "404 Not Found", yaml: None, request_id: None,
            body: r#"{"type":"urn:munarium:job-not-found","title":"Not found","status":404,"detail":"job not found"}"# },
    ).await;
    assert_eq!(refused.status.code(), Some(1));
    assert!(refused.stdout.is_empty());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("job not found"));
    let unreachable = exchange_command(
        &acceptor,
        &bundle,
        &["probe", "crm"],
        "fixture-token",
        Exchange {
            request: "POST /v1/datasources/crm/probe",
            status: "200 OK",
            yaml: None,
            request_id: None,
            body: r#"{"source":"crm","reachable":false,"breaker":"open","detail":"unreachable"}"#,
        },
    )
    .await;
    assert_eq!(unreachable.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&unreachable.stdout).unwrap()["reachable"],
        false
    );
}

async fn exchange_command(
    acceptor: &TlsAcceptor,
    bundle: &Path,
    args: &[&str],
    token: &'static str,
    exchange: Exchange<'static>,
) -> Output {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let server = tokio::spawn(serve_exchange(listener, acceptor.clone(), token, exchange));
    let output = invoke(url, Some(bundle), args, Some(token)).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(&output.stderr)))
        .unwrap();
    output
}

#[tokio::test]
#[ignore = "needs a TLS Matrix, MUNARIUM_MATRIX_TEST_URL and MUNARIUM_MATRIX_CA_BUNDLE_FILE"]
async fn private_ca_against_matrix() {
    munarium_matrix_adapter::install_crypto_provider();
    let url = std::env::var("MUNARIUM_MATRIX_TEST_URL").expect("Matrix TLS endpoint");
    assert!(
        url.starts_with("https://"),
        "the live caller test needs TLS"
    );
    let bundle = std::env::var_os("MUNARIUM_MATRIX_CA_BUNDLE_FILE").expect("Matrix CA bundle");
    let bundle = Path::new(&bundle);
    let token = std::env::var("MUNARIUM_MATRIX_TEST_TOKEN").ok();
    let untrusted = MatrixClient::new(&url, token.as_deref()).version().await;
    assert!(matches!(untrusted, Err(ClientError::Transport(_))));
    let trusted = MatrixClient::with_ca_bundle_file(&url, token.as_deref(), bundle).unwrap();
    assert!(!trusted.version().await.unwrap().version.is_empty());
    trusted.list("datasources", false).await.unwrap();

    assert_eq!(mxctl(url.clone(), None).await.status.code(), Some(1));
    let trusted = mxctl(url, Some(bundle)).await;
    assert!(
        trusted.status.success(),
        "{}",
        String::from_utf8_lossy(&trusted.stderr)
    );
}
