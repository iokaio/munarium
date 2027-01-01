// SPDX-License-Identifier: Apache-2.0

//! The TLS listener: rustls with the ring provider, TLS 1.2 and 1.3, ALPN
//! `http/1.1` only. The certificate authenticates the listener, not the
//! caller; the service bearer stays the caller's authentication.

use std::io::{self, Read};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::AbortHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::server::ServerConfig;
use tokio_rustls::rustls::sign::{CertifiedKey, SingleCertAndKey};
use tokio_rustls::server::TlsStream;

use crate::config::TlsFiles;

/// Largest certificate or key file read at startup.
const MAX_PEM_BYTES: u64 = 1024 * 1024;
/// Longest a client may take to complete its handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Most handshakes in progress at once; further connections wait in the backlog.
const MAX_HANDSHAKES: usize = 256;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Read a PEM file, bounded. Errors name the setting, never the path or contents.
fn read(path: &Path, unreadable: &'static str) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_PEM_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| invalid(unreadable))?;
    if bytes.len() as u64 > MAX_PEM_BYTES {
        return Err(invalid(unreadable));
    }
    Ok(bytes)
}

/// Load and check the certificate chain and key, and build the acceptor.
/// Every failure is a startup error that names the setting.
pub(crate) fn acceptor(files: &TlsFiles) -> io::Result<TlsAcceptor> {
    let certs = read(
        &files.cert_file,
        "LENS_TLS_CERT_FILE must name a readable file of at most 1 MiB",
    )?;
    let certs = CertificateDer::pem_slice_iter(&certs)
        .collect::<Result<Vec<_>, _>>()
        .ok()
        .filter(|certs| !certs.is_empty())
        .ok_or_else(|| invalid("LENS_TLS_CERT_FILE must hold PEM certificates, the leaf first"))?;
    let key = read(
        &files.key_file,
        "LENS_TLS_KEY_FILE must name a readable file of at most 1 MiB",
    )?;
    let mut keys = PrivateKeyDer::pem_slice_iter(&key)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid("LENS_TLS_KEY_FILE must hold one PEM private key"))?;
    let key = match keys.len() {
        1 => keys.remove(0),
        _ => return Err(invalid("LENS_TLS_KEY_FILE must hold one PEM private key")),
    };
    // rustls 0.23.48 deprecates the ring provider because it has no
    // post-quantum key exchange. Lens's dependency policy admits ring and
    // bans aws-lc-rs, so the ring provider is the one Lens can use.
    #[expect(deprecated, reason = "ring is the only provider deny.toml admits")]
    let provider = Arc::new(ring::default_provider());
    let signing_key = provider.key_provider.load_private_key(key).map_err(|_| {
        invalid("LENS_TLS_KEY_FILE holds a private key that the TLS provider does not support")
    })?;
    let certified = CertifiedKey::new(certs, signing_key);
    // Require a positive match: an unknown result is refused as well.
    certified.keys_match().map_err(|_| {
        invalid("LENS_TLS_KEY_FILE does not match the certificate in LENS_TLS_CERT_FILE")
    })?;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| invalid("the TLS provider does not support TLS 1.2 or 1.3"))?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified)));
    // axum is built with HTTP/1 only.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// A listener that completes each TLS handshake off the accept path, so a
/// slow or silent client cannot hold up others. A connection whose handshake
/// fails or times out is closed and never reaches the router; nothing is
/// served in plain HTTP.
pub(crate) struct TlsListener {
    accepted: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
    task: AbortHandle,
}

impl TlsListener {
    pub(crate) fn new(listener: TcpListener, acceptor: TlsAcceptor) -> io::Result<Self> {
        let local = listener.local_addr()?;
        let (sender, accepted) = mpsc::channel(MAX_HANDSHAKES);
        let task = tokio::spawn(accept_loop(listener, acceptor, sender)).abort_handle();
        Ok(Self {
            accepted,
            local,
            task,
        })
    }
}

impl Drop for TlsListener {
    fn drop(&mut self) {
        // Stop accepting and release the port when the server stops.
        self.task.abort();
    }
}

async fn accept_loop(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    sender: mpsc::Sender<(TlsStream<TcpStream>, SocketAddr)>,
) {
    let handshakes = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    loop {
        let Ok(permit) = handshakes.clone().acquire_owned().await else {
            return;
        };
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                if !matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                ) {
                    // As axum does for a plain listener, for example at the
                    // open file limit.
                    crate::output::diagnostic("Lens accept failed\n");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                continue;
            }
        };
        if sender.is_closed() {
            return;
        }
        let acceptor = acceptor.clone();
        let sender = sender.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Ok(Ok(stream)) =
                tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await
            {
                let _ = sender.send((stream, peer)).await;
            }
        });
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.accepted.recv().await {
            Some(accepted) => accepted,
            // The accept loop holds a sender for as long as this listener
            // exists, so this is unreachable; never return a connection.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local)
    }
}
