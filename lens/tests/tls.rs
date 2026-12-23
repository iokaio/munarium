// SPDX-License-Identifier: Apache-2.0

//! The TLS listener, with a certificate set generated for each run in a
//! temporary directory. Nothing here is committed.

mod common;

use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Reply, exchange};
use munarium_lens::{Config, StageBackend, TlsFiles, Transport};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

const BEARER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A temporary directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "lens-tls-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A CA and one leaf for `localhost` and `127.0.0.1`, as PEM.
struct CertSet {
    ca: String,
    leaf: String,
    key: String,
}

fn generate() -> CertSet {
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    CertSet {
        ca: ca.pem(),
        leaf: leaf.pem(),
        key: key.serialize_pem(),
    }
}

fn files(scratch: &Scratch, set: &CertSet) -> TlsFiles {
    TlsFiles {
        cert_file: scratch.write("lens.crt", &set.leaf),
        key_file: scratch.write("lens.key", &set.key),
    }
}

fn connector(ca_pem: &str, alpn: &[&[u8]]) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(cert.unwrap()).unwrap();
    }
    #[expect(deprecated, reason = "ring is the only provider deny.toml admits")]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    TlsConnector::from(Arc::new(config))
}

async fn tls_request(
    addr: SocketAddr,
    ca_pem: &str,
    method: &str,
    path: &str,
    json: Option<&str>,
    headers: &[(&str, &str)],
) -> Reply {
    let stream = TcpStream::connect(addr).await.unwrap();
    let stream = connector(ca_pem, &[b"http/1.1"])
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
        .unwrap();
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    exchange(stream, method, path, json, headers).await
}

struct Running {
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    server: JoinHandle<std::io::Result<()>>,
}

impl Running {
    async fn start(config: Config) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, shutdown) = oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            munarium_lens::serve_with(listener, &config, async move {
                let _ = shutdown.await;
            })
            .await
        });
        Self { addr, stop, server }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.server.await.unwrap().unwrap();
    }
}

fn reference(tls: TlsFiles, bearer: Option<PathBuf>) -> Config {
    Config {
        tls: Some(tls),
        service_bearer_file: bearer,
        embedding: StageBackend::Reference,
        reranking: StageBackend::Reference,
        reference_dimensions: 16,
        ..Config::default()
    }
}

#[tokio::test]
async fn serves_every_route_over_tls_with_the_bearer() {
    timeout(Duration::from_secs(10), async {
        let scratch = Scratch::new();
        let set = generate();
        let bearer = scratch.write("bearer", format!("{BEARER}\n"));
        let running = Running::start(reference(files(&scratch, &set), Some(bearer))).await;
        let addr = running.addr;
        let authorization = format!("Bearer {BEARER}");
        let auth = [("Authorization", authorization.as_str())];

        let reply = tls_request(addr, &set.ca, "GET", "/healthz", None, &[]).await;
        assert_eq!((reply.status, reply.body.as_str()), (204, ""));
        let reply = tls_request(addr, &set.ca, "GET", "/readyz", None, &[]).await;
        assert_eq!(reply.status, 401);
        let reply = tls_request(addr, &set.ca, "GET", "/readyz", None, &auth).await;
        assert_eq!(reply.status, 200);
        assert!(reply.body.contains(r#""version":"#), "{}", reply.body);
        let reply = tls_request(addr, &set.ca, "GET", "/v1/models", None, &auth).await;
        assert_eq!(reply.status, 200);
        let embed = r#"{"model":"lens-reference/embedding-v1-16d","input":["synthetic text"]}"#;
        let reply = tls_request(addr, &set.ca, "POST", "/v1/embeddings", Some(embed), &auth).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        let rerank = r#"{"model":"lens-reference/rerank-v1","query":"orchard","documents":["an orchard","a library"]}"#;
        let reply = tls_request(addr, &set.ca, "POST", "/v1/rerank", Some(rerank), &auth).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        running.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn plain_http_to_the_tls_port_is_not_answered() {
    timeout(Duration::from_secs(10), async {
        let scratch = Scratch::new();
        let set = generate();
        let running = Running::start(reference(files(&scratch, &set), None)).await;
        let mut stream = TcpStream::connect(running.addr).await.unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut reply = Vec::new();
        // The listener closes the connection, at most after a TLS alert.
        let _ = stream.read_to_end(&mut reply).await;
        assert!(
            !reply.windows(5).any(|window| window == b"HTTP/"),
            "plain HTTP was answered"
        );
        // The listener still serves TLS afterwards.
        let reply = tls_request(running.addr, &set.ca, "GET", "/healthz", None, &[]).await;
        assert_eq!(reply.status, 204);
        running.stop().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn offers_http1_only_and_presents_the_configured_certificate() {
    timeout(Duration::from_secs(10), async {
        let scratch = Scratch::new();
        let set = generate();
        let running = Running::start(reference(files(&scratch, &set), None)).await;
        let name = || ServerName::try_from("localhost").unwrap();
        // A client that offers only h2 finds no common protocol.
        let stream = TcpStream::connect(running.addr).await.unwrap();
        assert!(
            connector(&set.ca, &[b"h2"])
                .connect(name(), stream)
                .await
                .is_err()
        );
        // A client that trusts another CA refuses the listener.
        let other = generate();
        let stream = TcpStream::connect(running.addr).await.unwrap();
        assert!(
            connector(&other.ca, &[b"http/1.1"])
                .connect(name(), stream)
                .await
                .is_err()
        );
        // A name the certificate does not list is refused.
        let stream = TcpStream::connect(running.addr).await.unwrap();
        assert!(
            connector(&set.ca, &[b"http/1.1"])
                .connect(ServerName::try_from("lens.invalid").unwrap(), stream)
                .await
                .is_err()
        );
        running.stop().await;
    })
    .await
    .unwrap();
}

#[test]
fn rejects_bad_certificate_files_naming_the_setting() {
    let scratch = Scratch::new();
    let set = generate();
    let other = generate();
    let good = files(&scratch, &set);
    let missing = scratch.0.join("absent.pem");
    let directory = scratch.0.clone();
    let not_pem = scratch.write("not-pem.txt", "not a certificate\n");
    let other_key = scratch.write("other.key", &other.key);
    let two_keys = scratch.write("two.key", format!("{}{}", set.key, other.key));
    let cases = [
        (missing.clone(), good.key_file.clone(), "LENS_TLS_CERT_FILE"),
        (good.cert_file.clone(), missing, "LENS_TLS_KEY_FILE"),
        (
            directory.clone(),
            good.key_file.clone(),
            "LENS_TLS_CERT_FILE",
        ),
        (good.cert_file.clone(), directory, "LENS_TLS_KEY_FILE"),
        (not_pem.clone(), good.key_file.clone(), "LENS_TLS_CERT_FILE"),
        (good.cert_file.clone(), not_pem, "LENS_TLS_KEY_FILE"),
        (
            good.key_file.clone(),
            good.key_file.clone(),
            "LENS_TLS_CERT_FILE",
        ),
        (
            good.cert_file.clone(),
            good.cert_file.clone(),
            "LENS_TLS_KEY_FILE",
        ),
        (good.cert_file.clone(), two_keys, "LENS_TLS_KEY_FILE"),
        (good.cert_file.clone(), other_key, "LENS_TLS_KEY_FILE"),
    ];
    for (cert_file, key_file, variable) in cases {
        let config = Config {
            tls: Some(TlsFiles {
                cert_file,
                key_file,
            }),
            ..Config::default()
        };
        let error = Transport::load(&config)
            .err()
            .expect("files must be refused");
        let message = error.to_string();
        assert!(message.starts_with(variable), "{message}");
        assert!(
            !message.contains(&*scratch.0.to_string_lossy()),
            "{message}"
        );
    }
    let config = Config {
        tls: Some(good),
        ..Config::default()
    };
    assert!(Transport::load(&config).is_ok());
}

/// Path-valued variables, other variables, and the variable the error must name.
type StartupCase<'a> = (&'a [(&'a str, &'a Path)], &'a [(&'a str, &'a str)], &'a str);

/// Start the real binary with only the given `LENS_*` variables, a reference
/// backend and an ephemeral loopback port.
fn spawn(vars: &[(&str, &Path)], extra: &[(&str, &str)]) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_munarium-lens"));
    for (name, _) in std::env::vars() {
        if name.starts_with("LENS_") {
            command.env_remove(name);
        }
    }
    command
        .env("LENS_PORT", "0")
        .env("LENS_EMBEDDING_BACKEND", "reference")
        .env("LENS_DEVICE", "cpu")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (name, value) in vars {
        command.env(name, value);
    }
    for (name, value) in extra {
        command.env(name, value);
    }
    command.spawn().unwrap()
}

/// Wait for a process that must exit on its own, and return its stderr.
fn exits_with_error(mut child: Child) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("Lens kept running with an invalid transport setting");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(!status.success(), "{stderr}");
    stderr
}

#[test]
fn the_binary_refuses_to_start_without_a_valid_transport() {
    let scratch = Scratch::new();
    let set = generate();
    let other = generate();
    let good = files(&scratch, &set);
    let other_key = scratch.write("other.key", &other.key);
    let not_pem = scratch.write("not-pem.txt", "not a certificate\n");
    let cert = good.cert_file.as_path();
    let key = good.key_file.as_path();
    let cases: [StartupCase; 8] = [
        (&[], &[], "LENS_TLS_CERT_FILE"),
        (&[("LENS_TLS_CERT_FILE", cert)], &[], "LENS_TLS_KEY_FILE"),
        (
            &[
                ("LENS_TLS_CERT_FILE", &scratch.0),
                ("LENS_TLS_KEY_FILE", key),
            ],
            &[],
            "LENS_TLS_CERT_FILE",
        ),
        (
            &[("LENS_TLS_CERT_FILE", &not_pem), ("LENS_TLS_KEY_FILE", key)],
            &[],
            "LENS_TLS_CERT_FILE",
        ),
        (
            &[
                ("LENS_TLS_CERT_FILE", cert),
                ("LENS_TLS_KEY_FILE", &other_key),
            ],
            &[],
            "LENS_TLS_KEY_FILE",
        ),
        (&[], &[("LENS_TLS", "on")], "LENS_TLS"),
        (
            &[("LENS_TLS_CERT_FILE", cert)],
            &[("LENS_TLS", "disabled")],
            "LENS_TLS_CERT_FILE",
        ),
        (
            &[("LENS_TLS_KEY_FILE", key)],
            &[("LENS_TLS", "disabled")],
            "LENS_TLS_KEY_FILE",
        ),
    ];
    for (vars, extra, variable) in cases {
        let stderr = exits_with_error(spawn(vars, extra));
        assert!(stderr.contains(variable), "{variable}: {stderr}");
        // It stops before it binds, loads a model or reports a listener.
        assert!(!stderr.contains("Lens listening"), "{stderr}");
        assert!(!stderr.contains("Lens embedding stage"), "{stderr}");
    }
    let stderr = exits_with_error(spawn(&[], &[]));
    assert!(stderr.contains("LENS_TLS=disabled"), "{stderr}");
}

/// Read stderr lines until one contains `needle`, or the process exits.
fn read_until(child: &mut Child, needle: &str) -> String {
    let mut stderr = child.stderr.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let needle = needle.to_owned();
    std::thread::spawn(move || {
        let mut seen = Vec::new();
        let mut byte = [0u8; 1];
        while let Ok(1) = stderr.read(&mut byte) {
            seen.push(byte[0]);
            if String::from_utf8_lossy(&seen).contains(&needle) {
                break;
            }
        }
        let _ = sender.send(String::from_utf8_lossy(&seen).into_owned());
    });
    let seen = receiver.recv_timeout(Duration::from_secs(20));
    let _ = child.kill();
    let _ = child.wait();
    seen.expect("Lens did not report its listener")
}

#[test]
fn the_binary_reports_its_transport() {
    let scratch = Scratch::new();
    let set = generate();
    let good = files(&scratch, &set);
    let mut child = spawn(
        &[
            ("LENS_TLS_CERT_FILE", &good.cert_file),
            ("LENS_TLS_KEY_FILE", &good.key_file),
        ],
        &[],
    );
    let stderr = read_until(&mut child, "over TLS");
    assert!(stderr.contains("Lens listening on 127.0.0.1:"), "{stderr}");
    assert!(!stderr.contains("TLS is disabled"), "{stderr}");

    let mut child = spawn(&[], &[("LENS_TLS", "disabled")]);
    let stderr = read_until(&mut child, "over plain HTTP");
    assert!(
        stderr.contains("Lens warning: TLS is disabled (LENS_TLS=disabled)"),
        "{stderr}"
    );
}
