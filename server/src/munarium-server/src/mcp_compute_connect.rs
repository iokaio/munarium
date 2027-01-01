// SPDX-License-Identifier: Apache-2.0
//! A real loopback TLS listener exercises the boundary before Run.
use super::*;
use crate::test_support::certs::{LeafFault, RunPki};
use munarium_compute_wire::{fake::Disconnect, v1::compute_server::ComputeServer};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_stream::{wrappers::TcpListenerStream, StreamExt};
use tonic::transport::{Certificate, Identity, Server, ServerTlsConfig};

struct Listener {
    connection: Connection,
    accepted: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
    files: tempfile::TempDir,
    startup: Arc<tokio::sync::Notify>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Listener {
    async fn start(worker: FakeWorker, close_first: usize) -> Self {
        Self::serve(worker, close_first, false).await
    }
    async fn serve(worker: FakeWorker, close_first: usize, startup_probe: bool) -> Self {
        let pki = RunPki::generate();
        let leaf = pki.leaf(LeafFault::None);
        let client = rcgen::generate_simple_self_signed(vec!["munarium-server".into()]).unwrap();
        let files = tempfile::tempdir().unwrap();
        let [ca, cert, key] = ["ca.pem", "client.pem", "client.key"].map(|n| files.path().join(n));
        std::fs::write(&ca, pki.ca_pem()).unwrap();
        std::fs::write(&cert, client.cert.pem()).unwrap();
        std::fs::write(&key, client.signing_key.serialize_pem()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(leaf.cert_pem, leaf.key_pem))
            .client_ca_root(Certificate::from_pem(client.cert.pem()));
        let server = Server::builder()
            .tls_config(tls)
            .unwrap()
            .add_service(ComputeServer::new(worker));
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        let startup = Arc::new(tokio::sync::Notify::new());
        let started = startup.clone();
        let mut startup_probe = startup_probe;
        let incoming = TcpListenerStream::new(listener).filter(move |s| {
            if s.is_err() {
                return true;
            }
            // Let Server's independent startup probe succeed. Count
            // only the connections made on behalf of this request.
            if std::mem::take(&mut startup_probe) {
                started.notify_one();
                return true;
            }
            count.fetch_add(1, Ordering::SeqCst) >= close_first
        });
        let task = tokio::spawn(server.serve_with_incoming(incoming));
        let connection = Connection::from_lookup(|k| match k {
            "MUNARIUM_COMPUTE_URL" => Some(url.clone()),
            "MUNARIUM_COMPUTE_CA_FILE" => Some(ca.display().to_string()),
            "MUNARIUM_COMPUTE_CERT_FILE" => Some(cert.display().to_string()),
            "MUNARIUM_COMPUTE_KEY_FILE" => Some(key.display().to_string()),
            _ => None,
        })
        .unwrap()
        .unwrap();
        Self {
            connection,
            task,
            accepted,
            startup,
            files,
        }
    }
    fn attempts(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn reconnect_before_describe_but_never_retry_configuration_or_incompatibility() {
    let listener = Listener::start(worker(), 2).await;
    assert!(listener.connection.describe().await.is_some());
    assert_eq!(listener.attempts(), 3);
    let mut incompatible = worker();
    incompatible.description.protocol_version += 1;
    let listener = Listener::start(incompatible, 0).await;
    assert!(listener.connection.describe().await.is_none());
    assert_eq!(listener.attempts(), 1);
    let listener = Listener::start(worker(), 0).await;
    std::fs::write(
        listener.files.path().join("ca.pem"),
        RunPki::generate().ca_pem(),
    )
    .unwrap();
    assert!(listener.connection.describe().await.is_none());
    assert_eq!(listener.attempts(), 1);
    std::fs::remove_file(listener.files.path().join("client.key")).unwrap();
    assert!(listener.connection.describe().await.is_none());
    assert_eq!(listener.attempts(), 1);
}

#[tokio::test]
async fn a_client_certificate_rejected_by_the_worker_is_not_retried() {
    let listener = Listener::start(worker(), 0).await;
    let other = rcgen::generate_simple_self_signed(vec!["munarium-server".into()]).unwrap();
    std::fs::write(listener.files.path().join("client.pem"), other.cert.pem()).unwrap();
    std::fs::write(
        listener.files.path().join("client.key"),
        other.signing_key.serialize_pem(),
    )
    .unwrap();
    assert!(listener.connection.describe().await.is_none());
    assert_eq!(listener.attempts(), 1);
}

#[tokio::test]
async fn repeatedly_closed_connections_share_one_describe_deadline() {
    let listener = Listener::start(worker(), usize::MAX).await;
    let before = tokio::time::Instant::now();
    assert!(listener.connection.describe().await.is_none());
    // Exclude database admission, completion and fixture setup from this check.
    assert!(before.elapsed() < std::time::Duration::from_secs(4));
    assert!(listener.attempts() > 1);
}

#[tokio::test]
async fn reconnect_before_run_only_with_one_admission() {
    for case in ["third", "unreachable", "lost_after_upload"] {
        let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
            return;
        };
        let mut fake = worker();
        if case == "lost_after_upload" {
            fake.disconnect = Some(Disconnect::Uploaded);
        }
        let first = match case {
            "third" => 2,
            "unreachable" => usize::MAX,
            _ => 0,
        };
        let listener = Listener::serve(fake.clone(), first, true).await;
        let f = example(&url, &fake, |s| {
            s.compute = Some(listener.connection.clone())
        })
        .await;
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            listener.startup.notified(),
        )
        .await
        .unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(30), f.run())
            .await
            .unwrap();
        if case == "third" {
            assert_eq!(reply["structuredContent"]["derived"], true);
            assert_eq!(listener.attempts(), 3);
        } else {
            assert_eq!(problem_slug(&reply), "compute-unavailable");
            if case == "unreachable" {
                assert!(listener.attempts() > 1);
            } else {
                assert_eq!(listener.attempts(), 1);
            }
        }
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM mcp_invocations),(SELECT count(*) FROM mcp_compute_completions),(SELECT count(*) FROM evidence_access WHERE kind='compute')")
            .fetch_one(f.pool()).await.unwrap();
        assert_eq!(counts, (1, 1, 1));
        assert_eq!(
            fake.table_bytes(),
            if case == "unreachable" {
                0
            } else {
                CSV_BYTES.len() as u64
            }
        );
        f.pool().close().await;
    }
}
