// SPDX-License-Identifier: Apache-2.0
//! Listener TLS and `tls-init` (1.6.0, unit S-23), against the real binary.
//!
//! Every certificate here is generated for the run by `munarium-server
//! tls-init` into a temporary directory; nothing is read from or written to
//! the repository. The cases:
//!
//! - `tls-init` writes a set whose leaves chain to `ca.crt` and list their
//!   names, never writes the CA key, and refuses to overwrite;
//! - with TLS on, REST (API and console) and direct gRPC answer over TLS,
//!   ALPN accepts `h2` and `http/1.1`, a plain HTTP request to either port
//!   gets no HTTP response, and the ops listener stays plain HTTP;
//! - every invalid listener configuration exits with status 2, names the
//!   setting and binds nothing;
//! - `MUNARIUM_TLS=disabled` serves plain HTTP and logs one warning;
//! - every console cookie, the default v1.4 login's included, is `Secure`
//!   with the `__Host-` name over TLS or behind an https:// public URL, and
//!   no forwarded header changes that; `/mcp` answers over TLS;
//! - one-shot subcommands need no certificate.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use tokio_rustls::rustls;

/// The binary with nothing inherited from the caller's MUNARIUM_* settings.
fn bare() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_munarium-server"));
    for (key, _) in std::env::vars() {
        if key.starts_with("MUNARIUM_") {
            cmd.env_remove(key);
        }
    }
    cmd
}

/// The server with a minimal configuration: memory store, no authentication.
fn server() -> Command {
    let mut cmd = bare();
    cmd.env("MUNARIUM_STORE", "memory")
        .env("MUNARIUM_AUTH_MODE", "disabled");
    cmd
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A certificate set generated for this run.
fn tls_init(dir: &Path) -> PathBuf {
    let out = dir.join("tls");
    let result = bare()
        .args(["tls-init", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "tls-init: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    out
}

struct Running {
    child: Child,
    http: u16,
    grpc: u16,
    ops: u16,
    log: Vec<String>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts `cmd` on fresh loopback ports and waits for both planes.
fn start(mut cmd: Command) -> Running {
    let (http, grpc, ops) = (free_port(), free_port(), free_port());
    let mut child = cmd
        .env("MUNARIUM_HTTP_ADDR", format!("127.0.0.1:{http}"))
        .env("MUNARIUM_GRPC_ADDR", format!("127.0.0.1:{grpc}"))
        .env("MUNARIUM_OPS_ADDR", format!("127.0.0.1:{ops}"))
        .env("MUNARIUM_LOG", "info")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut log = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut planes = 0;
    while planes < 2 {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let line = rx
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("the planes never reported listening: {log:#?}"));
        if line.contains("REST plane listening") || line.contains("direct gRPC plane listening") {
            planes += 1;
        }
        log.push(line);
    }
    // The ops plane logs after gRPC; give it a moment to bind.
    std::thread::sleep(Duration::from_millis(300));
    Running {
        child,
        http,
        grpc,
        ops,
        log,
    }
}

/// Writes `contents` to `dir/name`, readable by its owner only on Unix (the
/// mode a usable key has), so that a fixture used as a key reaches the error
/// its case targets rather than the key-permission check.
fn private_file(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

fn with_set(set: &Path) -> Command {
    let mut cmd = server();
    cmd.env("MUNARIUM_TLS_CERT_FILE", set.join("server.crt"))
        .env("MUNARIUM_TLS_KEY_FILE", set.join("server.key"));
    cmd
}

fn https_client(ca: &Path) -> reqwest::ClientBuilder {
    let pem = std::fs::read(ca).unwrap();
    reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .timeout(Duration::from_secs(10))
}

/// Sends a plain HTTP/1.1 request and returns what came back within 3 s.
fn plain_request(port: u16) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let _ =
        stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    let mut got = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
    got
}

fn is_http_response(bytes: &[u8]) -> bool {
    bytes.starts_with(b"HTTP/")
}

#[test]
fn tls_init_writes_a_set_that_chains_and_refuses_to_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let set = tls_init(dir.path());
    let mut names: Vec<String> = std::fs::read_dir(&set)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "ca.crt",
            "lens.crt",
            "lens.key",
            "matrix.crt",
            "matrix.key",
            "server.crt",
            "server.key"
        ],
        "no CA key and nothing else"
    );

    // The verifier a TLS client runs: chain to ca.crt and the host name.
    use rustls::client::danger::ServerCertVerifier as _;
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut &std::fs::read(set.join("ca.crt")).unwrap()[..]) {
        roots.add(cert.unwrap()).unwrap();
    }
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let verifier =
        rustls::client::WebPkiServerVerifier::builder_with_provider(roots.into(), provider)
            .build()
            .unwrap();
    let now = rustls::pki_types::UnixTime::now();
    for service in ["server", "matrix", "lens"] {
        let pem = std::fs::read(set.join(format!("{service}.crt"))).unwrap();
        let leaf = rustls_pemfile::certs(&mut &pem[..])
            .next()
            .unwrap()
            .unwrap();
        for name in [service, "localhost", "127.0.0.1", "::1"] {
            let server_name = rustls::pki_types::ServerName::try_from(name).unwrap();
            verifier
                .verify_server_cert(&leaf, &[], &server_name, &[], now)
                .unwrap_or_else(|e| panic!("{service}.crt for {name}: {e}"));
        }
        let other = rustls::pki_types::ServerName::try_from("elsewhere.example").unwrap();
        assert!(verifier
            .verify_server_cert(&leaf, &[], &other, &[], now)
            .is_err());
        let key = std::fs::read_to_string(set.join(format!("{service}.key"))).unwrap();
        assert!(
            key.starts_with("-----BEGIN PRIVATE KEY-----"),
            "{service}.key"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(set.join(format!("{service}.key")))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "{service}.key is readable by others");
        }
    }

    // A second run into the same directory fails and changes nothing.
    let before: Vec<Vec<u8>> = names
        .iter()
        .map(|n| std::fs::read(set.join(n)).unwrap())
        .collect();
    let again = bare()
        .args(["tls-init", "--out"])
        .arg(&set)
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&again.stderr).contains("already exists"));
    let after: Vec<Vec<u8>> = names
        .iter()
        .map(|n| std::fs::read(set.join(n)).unwrap())
        .collect();
    assert_eq!(before, after);
    assert_eq!(std::fs::read_dir(&set).unwrap().count(), names.len());

    // It needs no other setting, and a usage error is status 2.
    let usage = bare().arg("tls-init").output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_console_and_grpc_answer_over_tls_and_never_in_plaintext() {
    let dir = tempfile::tempdir().unwrap();
    let set = tls_init(dir.path());
    let running = start(with_set(&set));
    assert!(
        !running
            .log
            .iter()
            .any(|l| l.contains("MUNARIUM_TLS=disabled")),
        "no plaintext warning with TLS on: {:#?}",
        running.log
    );
    let ca = set.join("ca.crt");

    // REST over TLS, h2 and http/1.1 both negotiated by ALPN.
    let base = format!("https://localhost:{}", running.http);
    let h2 = https_client(&ca).build().unwrap();
    let resp = h2.get(format!("{base}/healthz")).send().await.unwrap();
    assert!(resp.status().is_success());
    assert_eq!(resp.version(), reqwest::Version::HTTP_2, "ALPN offers h2");
    let h1 = https_client(&ca).http1_only().build().unwrap();
    let resp = h1.get(format!("{base}/healthz")).send().await.unwrap();
    assert!(resp.status().is_success());
    assert_eq!(
        resp.version(),
        reqwest::Version::HTTP_11,
        "ALPN offers http/1.1"
    );
    // The console and the API are the same listener.
    let resp = h2.get(format!("{base}/admin/login")).send().await.unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let resp = h2.get(format!("{base}/openapi.json")).send().await.unwrap();
    assert!(resp.status().is_success());
    // By address as well as by name: the leaf lists 127.0.0.1.
    let resp = h2
        .get(format!("https://127.0.0.1:{}/healthz", running.http))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());

    // Without the CA the certificate is refused.
    let untrusted = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    assert!(untrusted
        .get(format!("{base}/healthz"))
        .send()
        .await
        .is_err());

    // Direct gRPC over TLS.
    let tls = tonic::transport::ClientTlsConfig::new()
        .ca_certificate(tonic::transport::Certificate::from_pem(
            std::fs::read(&ca).unwrap(),
        ))
        .domain_name("localhost");
    let channel =
        tonic::transport::Channel::from_shared(format!("https://localhost:{}", running.grpc))
            .unwrap()
            .tls_config(tls)
            .unwrap()
            .connect()
            .await
            .expect("gRPC over TLS");
    let mut health = tonic_health::pb::health_client::HealthClient::new(channel);
    let status = health
        .check(tonic_health::pb::HealthCheckRequest {
            service: String::new(),
        })
        .await
        .expect("gRPC health over TLS");
    assert_eq!(
        status.into_inner().status,
        tonic_health::pb::health_check_response::ServingStatus::Serving as i32
    );
    // Cleartext HTTP/2 (h2c) to the gRPC port gets nowhere.
    let h2c = tonic::transport::Channel::from_shared(format!("http://127.0.0.1:{}", running.grpc))
        .unwrap()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(5))
        .connect()
        .await;
    if let Ok(channel) = h2c {
        let mut health = tonic_health::pb::health_client::HealthClient::new(channel);
        assert!(health
            .check(tonic_health::pb::HealthCheckRequest {
                service: String::new()
            })
            .await
            .is_err());
    }

    // No fallback: plain HTTP to either TLS port gets no HTTP response.
    let (http, grpc, ops) = (running.http, running.grpc, running.ops);
    let (rest_bytes, grpc_bytes, ops_bytes) = tokio::task::spawn_blocking(move || {
        (plain_request(http), plain_request(grpc), plain_request(ops))
    })
    .await
    .unwrap();
    assert!(!is_http_response(&rest_bytes), "REST answered plain HTTP");
    assert!(!is_http_response(&grpc_bytes), "gRPC answered plain HTTP");
    // The ops listener is unchanged: plain HTTP for probes and scrapers.
    assert!(
        ops_bytes.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&ops_bytes)
    );
}

#[test]
fn plaintext_is_served_only_by_the_explicit_opt_out_with_one_warning() {
    let mut cmd = server();
    cmd.env("MUNARIUM_TLS", "disabled");
    let running = start(cmd);
    let warnings = running
        .log
        .iter()
        .filter(|l| l.contains("WARN") && l.contains("MUNARIUM_TLS=disabled"))
        .count();
    assert_eq!(warnings, 1, "{:#?}", running.log);
    let bytes = plain_request(running.http);
    assert!(
        bytes.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&bytes)
    );
}

/// Runs `cmd` on a port this test holds free, expects exit status 2 with a
/// configuration error naming `expected`, and checks the port was not bound.
fn assert_refused(mut cmd: Command, expected: &str) {
    let http = free_port();
    let out = cmd
        .env("MUNARIUM_HTTP_ADDR", format!("127.0.0.1:{http}"))
        .env("MUNARIUM_GRPC_ADDR", "disabled")
        .env("MUNARIUM_OPS_ADDR", "127.0.0.1:0")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(2), "{expected}: {stderr}");
    assert!(stderr.contains("config error:"), "{stderr}");
    assert!(
        stderr.contains(expected),
        "expected {expected:?} in {stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(!stdout.contains("listening"), "bound a listener: {stdout}");
    // The port is still free: nothing was bound.
    TcpListener::bind(("127.0.0.1", http)).expect("the port was left unbound");
}

#[test]
fn every_invalid_listener_configuration_stops_startup_before_binding() {
    let dir = tempfile::tempdir().unwrap();
    let set = tls_init(dir.path());
    let garbage = dir.path().join("not-pem.txt");
    std::fs::write(&garbage, "this is not a certificate\n").unwrap();
    // The same kind of bytes as a key fixture, readable by its owner only, so
    // that on Unix the key-permission check passes and the case reaches the
    // PEM error it targets (the permission case has its own fixture below).
    let garbage_key = private_file(dir.path(), "not-pem.key", "this is not a key\n");
    let absent = dir.path().join("absent.pem");

    // No certificate and no opt-out.
    assert_refused(server(), "MUNARIUM_TLS_CERT_FILE is not set");
    // A certificate without a key.
    let mut cmd = server();
    cmd.env("MUNARIUM_TLS_CERT_FILE", set.join("server.crt"));
    assert_refused(cmd, "MUNARIUM_TLS_KEY_FILE is not set");
    // An unreadable (missing) file.
    // Each message is matched whole enough that another error (such as the
    // key-permission check, which Windows never reaches) cannot stand in.
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS_CERT_FILE", &absent);
    assert_refused(cmd, "MUNARIUM_TLS_CERT_FILE");
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS_CERT_FILE", &absent);
    assert_refused(cmd, "cannot read the file");
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS_KEY_FILE", &absent);
    assert_refused(cmd, "MUNARIUM_TLS_KEY_FILE");
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS_KEY_FILE", &absent);
    assert_refused(cmd, "cannot read the file");
    // Not PEM.
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS_CERT_FILE", &garbage);
    assert_refused(cmd, "not a PEM file holding a certificate chain");
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS_KEY_FILE", &garbage_key);
    assert_refused(cmd, "not a PEM file holding a private key");
    // A key that does not match the certificate.
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS_KEY_FILE", set.join("matrix.key"));
    assert_refused(cmd, "does not match the certificate");
    // A key other users can read (Unix; Windows has no mode bits).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let open = dir.path().join("open.key");
        std::fs::copy(set.join("server.key"), &open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut cmd = with_set(&set);
        cmd.env("MUNARIUM_TLS_KEY_FILE", &open);
        assert_refused(cmd, "lets other users read the private key");
    }
    // An unknown value.
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS", "off");
    assert_refused(cmd, "MUNARIUM_TLS must be enabled or disabled");
    // `disabled` with a certificate setting.
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_TLS", "disabled");
    assert_refused(cmd, "is set but MUNARIUM_TLS=disabled");
    // `disabled` with the platform profile.
    let mut cmd = server();
    cmd.env("MUNARIUM_TLS", "disabled")
        .env("MUNARIUM_AUTHORITY_PROFILE", "platform-v1");
    assert_refused(
        cmd,
        "cannot be combined with MUNARIUM_AUTHORITY_PROFILE=platform-v1",
    );
    // A public URL that is not an origin, and one that contradicts TLS.
    let mut cmd = server();
    cmd.env("MUNARIUM_TLS", "disabled").env(
        "MUNARIUM_CONSOLE_PUBLIC_URL",
        "https://console.example/admin",
    );
    assert_refused(cmd, "MUNARIUM_CONSOLE_PUBLIC_URL");
    let mut cmd = with_set(&set);
    cmd.env("MUNARIUM_CONSOLE_PUBLIC_URL", "http://console.example");
    assert_refused(cmd, "MUNARIUM_CONSOLE_PUBLIC_URL");
}

/// The token the console tests sign in with: a static mgmt token.
const MGMT: &str = "console-mgmt-token";

/// `cmd` with static authentication, the mgmt token, and `login` (`None`
/// leaves `MUNARIUM_CONSOLE_SESSIONS` unset: the default v1.4 login).
fn console(mut cmd: Command, login: Option<&str>) -> Command {
    cmd.env("MUNARIUM_AUTH_MODE", "static")
        .env("MUNARIUM_STATIC_TOKENS", format!("{MGMT}:t:mgmt"));
    if let Some(login) = login {
        cmd.env("MUNARIUM_CONSOLE_SESSIONS", login);
    }
    cmd
}

fn set_cookies(resp: &reqwest::Response) -> Vec<String> {
    resp.headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect()
}

/// What one console sign-in and sign-out set, each request carrying
/// `headers`.
struct RoundTrip {
    /// The `Set-Cookie` headers of the sign-in.
    issued: Vec<String>,
    /// The `Set-Cookie` headers of the sign-out.
    cleared: Vec<String>,
}

/// Signs in through the console form, opens a console page with the cookie
/// it got, and signs out with that page's CSRF token, over `client`.
async fn round_trip(
    client: &reqwest::Client,
    base: &str,
    cookie_name: &str,
    headers: &[(&str, &str)],
) -> RoundTrip {
    let with = |mut req: reqwest::RequestBuilder| {
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req
    };
    let resp = with(client.post(format!("{base}/admin/login")))
        .form(&[("token", MGMT)])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::SEE_OTHER, "sign-in");
    let issued = set_cookies(&resp);
    let value = issued
        .iter()
        .find_map(|c| c.strip_prefix(&format!("{cookie_name}=")))
        .unwrap_or_else(|| panic!("{cookie_name} not issued with {headers:?}: {issued:?}"))
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let cookie = format!("{cookie_name}={value}");
    // Submit the issue form's GET fields to open the confirmation form.
    // Its CSRF token also authorizes sign-out for this cookie.
    let page = with(client.get(format!("{base}/admin/tokens/issue")))
        .query(&[
            ("review", "1"),
            ("uid", "tls-fixture"),
            ("scope_query", "1"),
        ])
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        page.status(),
        reqwest::StatusCode::OK,
        "the cookie opens the console"
    );
    let body = page.text().await.unwrap();
    assert!(body.contains("Review capability token"));
    let marker = r#"name="_csrf" value=""#;
    let start = body.find(marker).expect("a CSRF token") + marker.len();
    let csrf = &body[start..start + body[start..].find('"').unwrap()];
    let resp = with(client.post(format!("{base}/admin/logout")))
        .header(reqwest::header::COOKIE, &cookie)
        .form(&[("_csrf", csrf)])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::SEE_OTHER, "sign-out");
    RoundTrip {
        issued,
        cleared: set_cookies(&resp),
    }
}

const SECURE_ATTRS: &str = "; HttpOnly; SameSite=Strict; Secure; Path=/";
const PLAIN_ATTRS: &str = "; HttpOnly; SameSite=Strict; Path=/admin";

/// Every cookie in `trip` has the `__Host-` name and `Secure; Path=/`, the
/// expected cookie is issued and cleared, and nothing is plain.
fn assert_secure(trip: &RoundTrip, cookie_name: &str, context: &str) {
    for c in trip.issued.iter().chain(&trip.cleared) {
        assert!(c.starts_with("__Host-"), "{context}: {c}");
        assert!(c.ends_with(SECURE_ATTRS), "{context}: {c}");
    }
    assert!(
        trip.cleared
            .iter()
            .any(|c| c.starts_with(&format!("{cookie_name}=; Max-Age=0;"))),
        "{context}: {cookie_name} not cleared: {:?}",
        trip.cleared
    );
}

/// The default console login (MUNARIUM_CONSOLE_SESSIONS unset, the v1.4
/// cookie that carries the mgmt token) and the session login, on a real TLS
/// listener: every console cookie is `Secure` with the `__Host-` name and
/// `Path=/`, even with MUNARIUM_CONSOLE_COOKIE_SECURE=false, which logs that
/// it is overridden. MCP answers on the same TLS listener.
#[tokio::test(flavor = "multi_thread")]
async fn every_console_cookie_is_secure_on_a_tls_listener() {
    let dir = tempfile::tempdir().unwrap();
    let set = tls_init(dir.path());
    let client = https_client(&set.join("ca.crt"))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for (login, cookie_name) in [
        (None, "__Host-munarium_admin"),
        (Some("legacy"), "__Host-munarium_admin"),
        (Some("enabled"), "__Host-munarium_console"),
    ] {
        let mut cmd = console(with_set(&set), login);
        cmd.env("MUNARIUM_CONSOLE_COOKIE_SECURE", "false")
            .env("MUNARIUM_MCP", "enabled")
            .env(
                "MUNARIUM_TOKEN_SECRET",
                "s23-test-secret-0123456789abcdef0123456789",
            );
        let running = start(cmd);
        assert!(
            running
                .log
                .iter()
                .any(|l| l.contains("MUNARIUM_CONSOLE_COOKIE_SECURE=false is overridden")),
            "{login:?}: {:#?}",
            running.log
        );
        let base = format!("https://localhost:{}", running.http);
        let trip = round_trip(&client, &base, cookie_name, &[]).await;
        assert_secure(&trip, cookie_name, &format!("{login:?}"));
        assert!(
            !trip.issued.iter().any(|c| c.starts_with("__munarium_")),
            "{login:?}: a plain cookie was issued: {:?}",
            trip.issued
        );

        // /mcp on the TLS listener: the MCP handler answers (an unauthenticated
        // call is refused with its own challenge).
        let resp = client
            .post(format!("{base}/mcp"))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED, "/mcp");
        assert_eq!(
            resp.headers()[reqwest::header::WWW_AUTHENTICATE],
            "Bearer realm=\"munarium-mcp\""
        );
    }
}

/// The load-balancer pattern (moved from the dashboard unit tests): a
/// plaintext listener behind an https:// MUNARIUM_CONSOLE_PUBLIC_URL issues
/// and clears the `Secure` `__Host-` cookie whatever the request says about
/// its scheme, and a plaintext listener with no public URL keeps the plain
/// cookie even when a request claims HTTPS. Forwarded headers decide nothing,
/// under the default login and the session login alike.
#[tokio::test(flavor = "multi_thread")]
async fn the_cookie_follows_configuration_not_forwarded_headers() {
    let forwarded: [&[(&str, &str)]; 3] = [
        &[],
        &[("x-forwarded-proto", "http")],
        &[
            ("x-forwarded-proto", "https"),
            ("forwarded", "proto=https"),
            ("x-forwarded-ssl", "on"),
        ],
    ];
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    for (login, plain_name) in [
        (None, "__munarium_admin"),
        (Some("enabled"), "__munarium_console"),
    ] {
        for upstream in [true, false] {
            let mut cmd = console(server(), login);
            cmd.env("MUNARIUM_TLS", "disabled")
                .env("MUNARIUM_CONSOLE_COOKIE_SECURE", "false");
            if upstream {
                cmd.env("MUNARIUM_CONSOLE_PUBLIC_URL", "https://console.example");
            }
            let running = start(cmd);
            let base = format!("http://127.0.0.1:{}", running.http);
            for headers in forwarded {
                let context = format!("{login:?} upstream={upstream} {headers:?}");
                if upstream {
                    let name = format!("__Host-{}", &plain_name[2..]);
                    let trip = round_trip(&client, &base, &name, headers).await;
                    assert_secure(&trip, &name, &context);
                } else {
                    let trip = round_trip(&client, &base, plain_name, headers).await;
                    for c in trip.issued.iter().chain(&trip.cleared) {
                        assert!(!c.starts_with("__Host-"), "{context}: {c}");
                        assert!(c.ends_with(PLAIN_ATTRS), "{context}: {c}");
                    }
                }
            }
        }
    }
}

/// One-shot subcommands bind no listener, so they read no certificate and
/// need no plaintext opt-out: `console-fleet` with neither reaches its own
/// checks instead of a TLS configuration error.
#[test]
fn one_shot_subcommands_need_no_certificate() {
    let out = server().args(["console-fleet", "status"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("MUNARIUM_TLS"), "{stderr}");
    assert!(
        stderr.contains("console-fleet requires MUNARIUM_STORE=postgres"),
        "{stderr}"
    );
}

#[test]
fn document_defaults_is_an_operator_command_without_a_listener() {
    for action in ["preview", "accept"] {
        let out = server()
            .args(["document-defaults", action])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains("document-defaults requires MUNARIUM_STORE=postgres"),
            "{stderr}"
        );
        assert!(!stderr.contains("MUNARIUM_TLS"), "{stderr}");
    }
}

// Keep the guard outside the source tree it checks so its forbidden-header
// literals are never mistaken for reads. Every dashboard Rust file is scanned.
fn console_sources(path: PathBuf) -> Vec<PathBuf> {
    let mut pending = vec![path];
    let mut sources = Vec::new();
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                std::fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            sources.push(path);
        }
    }
    sources
}

fn forwarded_scheme_name(source: &str) -> Option<&'static str> {
    let mut symbolic = source.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_');
    if symbolic.any(|name| {
        matches!(
            name,
            "FORWARDED"
                | "X_FORWARDED_PROTO"
                | "X_FORWARDED_SSL"
                | "X_FORWARDED_SCHEME"
                | "X_URL_SCHEME"
                | "FRONT_END_HTTPS"
        )
    }) {
        return Some("forwarded scheme header constant");
    }
    let source = source.to_ascii_lowercase();
    [
        "x-forwarded-proto",
        "x-forwarded-ssl",
        "x-forwarded-scheme",
        "x-url-scheme",
        "front-end-https",
        "\"forwarded\"",
    ]
    .into_iter()
    .find(|name| source.contains(name))
}

#[test]
fn console_sources_never_read_forwarded_schemes() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let console_modules = std::fs::read_dir(&source)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("console_") && name.ends_with(".rs"))
        });
    for path in console_sources(source.join("dashboard"))
        .into_iter()
        .chain(console_modules)
    {
        if let Some(header) = forwarded_scheme_name(&std::fs::read_to_string(&path).unwrap()) {
            panic!("{path:?} names a forwarded scheme header: {header}");
        }
    }
}

#[test]
fn forwarded_scheme_source_guard_checks_nested_console_modules() {
    let directory = tempfile::tempdir().unwrap();
    let nested = directory.path().join("matrix");
    std::fs::create_dir(&nested).unwrap();
    let source = nested.join("fixture.rs");
    std::fs::write(&source, r#"headers.get("X-Forwarded-Proto")"#).unwrap();
    assert_eq!(
        console_sources(directory.path().into()).as_slice(),
        std::slice::from_ref(&source)
    );
    assert_eq!(
        forwarded_scheme_name(&std::fs::read_to_string(source).unwrap()),
        Some("x-forwarded-proto")
    );
}
