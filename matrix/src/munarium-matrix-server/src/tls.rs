// SPDX-License-Identifier: Apache-2.0
//! Transport security: the REST and gRPC listeners, and the outbound rule.
//!
//! Five settings, all read once at startup:
//!
//! | Setting | Default | Meaning |
//! |---|---|---|
//! | `MUNARIUM_MATRIX_TLS` | `enabled` | `disabled` is the explicit plaintext opt-out for REST and gRPC |
//! | `MUNARIUM_MATRIX_TLS_CERT_FILE` | none | PEM chain, leaf first; required while TLS is enabled |
//! | `MUNARIUM_MATRIX_TLS_KEY_FILE` | none | PEM private key matching the leaf |
//! | `MUNARIUM_MATRIX_OUTBOUND_TLS` | `required` | `optional` accepts `http://` Server and issuer addresses |
//! | `MUNARIUM_MATRIX_CA_BUNDLE_FILE` | none | extra PEM trust anchors for those calls |
//!
//! Every problem is a startup error that names the setting, so the process
//! never binds a port it would then serve in plaintext by accident. A TLS
//! listener answers TLS only: plain HTTP to it fails the handshake and is
//! neither answered nor redirected. The ops listener (`/healthz`, `/readyz`,
//! `/metrics`) carries no credential and no tenant data and stays plain HTTP
//! by design, so probes and scrapers need no trust configuration.
//!
//! TLS 1.2 and 1.3 with rustls's safe defaults and the ring provider. REST
//! offers `h2` and `http/1.1` by ALPN; gRPC offers `h2`. The certificate
//! authenticates the listener, not the caller: tokens stay the
//! authentication.

use munarium_matrix_server_client::{OutboundPolicy, OutboundTls};
use rustls_pki_types::pem::PemObject as _;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::server::TlsStream;

/// How long a client may take to finish the handshake. A connection that
/// stalls is dropped without holding up anyone else's.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Handshakes finished and waiting for the server to take them.
const ACCEPT_QUEUE: usize = 128;

/// The certificate and key the listeners serve, loaded and checked.
pub struct ListenerCert {
    /// The configured paths, for display. Never the contents.
    pub cert_file: String,
    pub key_file: String,
    rest: Arc<rustls::ServerConfig>,
    grpc: Arc<rustls::ServerConfig>,
}

impl fmt::Debug for ListenerCert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The rustls configs hold the private key; they are never printed.
        f.debug_struct("ListenerCert")
            .field("cert_file", &self.cert_file)
            .field("key_file", &self.key_file)
            .finish_non_exhaustive()
    }
}

impl ListenerCert {
    /// Read and check the two files.
    pub fn load(cert_file: &str, key_file: &str) -> Result<Self, String> {
        let cert_pem = std::fs::read(cert_file)
            .map_err(|e| format!("MUNARIUM_MATRIX_TLS_CERT_FILE {cert_file}: {e}"))?;
        let key_pem = zeroize::Zeroizing::new(
            std::fs::read(key_file)
                .map_err(|e| format!("MUNARIUM_MATRIX_TLS_KEY_FILE {key_file}: {e}"))?,
        );
        Self::from_pem(cert_file, &cert_pem, key_file, &key_pem)
    }

    /// As [`Self::load`], from bytes already read; the paths are for
    /// messages and display. No message quotes the key file's contents.
    pub fn from_pem(
        cert_file: &str,
        cert_pem: &[u8],
        key_file: &str,
        key_pem: &[u8],
    ) -> Result<Self, String> {
        let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
            .collect::<Result<_, _>>()
            .map_err(|_| {
                format!(
                    "MUNARIUM_MATRIX_TLS_CERT_FILE {cert_file}: not a valid PEM certificate chain"
                )
            })?;
        if chain.is_empty() {
            return Err(format!(
                "MUNARIUM_MATRIX_TLS_CERT_FILE {cert_file}: contains no PEM certificate"
            ));
        }
        let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|_| {
            format!("MUNARIUM_MATRIX_TLS_KEY_FILE {key_file}: contains no valid PEM private key")
        })?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let build = |alpn: &[&[u8]]| -> Result<Arc<rustls::ServerConfig>, String> {
            let mut config = rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .map_err(|e| format!("TLS configuration: {e}"))?
                .with_no_client_auth()
                .with_single_cert(chain.clone(), key.clone_key())
                .map_err(|e| match e {
                    rustls::Error::InconsistentKeys(_) => format!(
                        "MUNARIUM_MATRIX_TLS_KEY_FILE {key_file} does not match the certificate in \
                         MUNARIUM_MATRIX_TLS_CERT_FILE {cert_file}"
                    ),
                    other => format!(
                        "MUNARIUM_MATRIX_TLS_KEY_FILE {key_file} cannot serve the certificate in \
                         MUNARIUM_MATRIX_TLS_CERT_FILE {cert_file}: {other}"
                    ),
                })?;
            config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
            Ok(Arc::new(config))
        };
        Ok(Self {
            cert_file: cert_file.to_string(),
            key_file: key_file.to_string(),
            rest: build(&[b"h2", b"http/1.1"])?,
            grpc: build(&[b"h2"])?,
        })
    }

    /// The REST listener's configuration: ALPN `h2` and `http/1.1`.
    pub fn rest_config(&self) -> Arc<rustls::ServerConfig> {
        self.rest.clone()
    }

    /// The gRPC listener's configuration: ALPN `h2`.
    pub fn grpc_config(&self) -> Arc<rustls::ServerConfig> {
        self.grpc.clone()
    }
}

/// `MUNARIUM_MATRIX_TLS` and its files.
#[derive(Debug, Clone)]
pub enum ListenerTls {
    /// Plain HTTP, by explicit setting.
    Disabled,
    Enabled(Arc<ListenerCert>),
}

/// The five transport settings, parsed and checked.
#[derive(Debug, Clone)]
pub struct Transport {
    pub listener: ListenerTls,
    pub outbound: OutboundTls,
}

impl Transport {
    /// Every opt-out set: plaintext listeners and `http://` peers accepted,
    /// which is how 1.5 behaved. For tests and in-process harnesses that
    /// build a [`crate::config::Config`] by hand; a deployment reaches it only
    /// by setting both opt-outs.
    pub fn plaintext() -> Self {
        Self {
            listener: ListenerTls::Disabled,
            outbound: OutboundTls::optional(),
        }
    }

    /// Read the settings through `env`, which takes the name without the
    /// `MUNARIUM_MATRIX_` prefix and treats a blank value as unset.
    pub fn from_lookup(env: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let cert_file = env("TLS_CERT_FILE");
        let key_file = env("TLS_KEY_FILE");
        let mode = env("TLS").map(|v| v.trim().to_lowercase());
        let listener = match mode.as_deref() {
            None | Some("enabled") => {
                let missing = |key: &str| {
                    format!(
                        "MUNARIUM_MATRIX_TLS is enabled (the default) and MUNARIUM_MATRIX_{key} is unset: \
                         set MUNARIUM_MATRIX_TLS_CERT_FILE and MUNARIUM_MATRIX_TLS_KEY_FILE, \
                         or set MUNARIUM_MATRIX_TLS=disabled to serve plain HTTP explicitly"
                    )
                };
                let cert = cert_file.ok_or_else(|| missing("TLS_CERT_FILE"))?;
                let key = key_file.ok_or_else(|| missing("TLS_KEY_FILE"))?;
                ListenerTls::Enabled(Arc::new(ListenerCert::load(&cert, &key)?))
            }
            Some("disabled") => {
                let given: Vec<&str> = [
                    ("MUNARIUM_MATRIX_TLS_CERT_FILE", &cert_file),
                    ("MUNARIUM_MATRIX_TLS_KEY_FILE", &key_file),
                ]
                .into_iter()
                .filter(|(_, v)| v.is_some())
                .map(|(k, _)| k)
                .collect();
                if !given.is_empty() {
                    return Err(format!(
                        "MUNARIUM_MATRIX_TLS=disabled is set together with {}: remove the \
                         certificate settings to serve plain HTTP, or remove \
                         MUNARIUM_MATRIX_TLS=disabled to serve TLS",
                        given.join(" and ")
                    ));
                }
                ListenerTls::Disabled
            }
            Some(other) => {
                return Err(format!(
                    "MUNARIUM_MATRIX_TLS must be enabled or disabled, got '{other}'"
                ))
            }
        };

        let outbound = match env("OUTBOUND_TLS")
            .map(|v| v.trim().to_lowercase())
            .as_deref()
        {
            None | Some("required") => OutboundTls::required(),
            Some("optional") => OutboundTls::optional(),
            Some(other) => {
                return Err(format!(
                    "MUNARIUM_MATRIX_OUTBOUND_TLS must be required or optional, got '{other}'"
                ))
            }
        };
        let outbound = match env("CA_BUNDLE_FILE") {
            Some(path) => outbound.with_ca_bundle_file(path.trim())?,
            None => outbound,
        };
        Ok(Self { listener, outbound })
    }

    /// One line per opt-out in force, for the startup log at warn level.
    pub fn opt_out_warnings(&self) -> Vec<&'static str> {
        let mut warnings = Vec::new();
        if matches!(self.listener, ListenerTls::Disabled) {
            warnings.push(
                "MUNARIUM_MATRIX_TLS=disabled: the REST and gRPC listeners serve plain HTTP, by \
                 explicit setting; anything between a caller and Matrix can read its tokens",
            );
        }
        if self.outbound.policy() == OutboundPolicy::Optional {
            warnings.push(
                "MUNARIUM_MATRIX_OUTBOUND_TLS=optional: http:// addresses for Munarium Server and \
                 the operator issuer are accepted, by explicit setting; a token sent to one travels \
                 without TLS",
            );
        }
        warnings
    }
}

/// A TCP listener that hands over only connections whose TLS handshake
/// finished. Handshakes run concurrently, each bounded by a timeout, so one
/// slow or hostile client cannot stall the others. Nothing that fails the
/// handshake, plain HTTP included, ever reaches the router.
pub struct TlsListener {
    accepted: tokio::sync::mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
}

impl TlsListener {
    pub fn new(tcp: TcpListener, config: Arc<rustls::ServerConfig>) -> std::io::Result<Self> {
        let local = tcp.local_addr()?;
        let (tx, accepted) = tokio::sync::mpsc::channel(ACCEPT_QUEUE);
        let acceptor = tokio_rustls::TlsAcceptor::from(config);
        tokio::spawn(async move {
            loop {
                let (stream, peer) = tokio::select! {
                    // The listener was dropped: stop accepting.
                    _ = tx.closed() => return,
                    r = tcp.accept() => match r {
                        Ok(pair) => pair,
                        Err(e) => {
                            // Too many open files and the like: back off
                            // rather than spin, as axum's own loop does.
                            tracing::debug!(error = %e, "TLS listener accept failed");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        }
                    },
                };
                let (acceptor, tx) = (acceptor.clone(), tx.clone());
                tokio::spawn(async move {
                    match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                        Ok(Ok(tls)) => {
                            let _ = tx.send((tls, peer)).await;
                        }
                        // The reason is rustls's, never the peer's bytes.
                        Ok(Err(e)) => tracing::debug!(error = %e, "TLS handshake failed"),
                        Err(_) => tracing::debug!("TLS handshake timed out"),
                    }
                });
            }
        });
        Ok(Self { accepted, local })
    }

    /// The accepted connections as a stream, for tonic.
    pub fn into_incoming(
        self,
    ) -> impl tokio_stream::Stream<Item = Result<TlsStream<TcpStream>, std::io::Error>> {
        use tokio_stream::StreamExt as _;
        tokio_stream::wrappers::ReceiverStream::new(self.accepted).map(|(tls, _)| Ok(tls))
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.accepted.recv().await {
            Some(pair) => pair,
            // The acceptor only stops when this listener is dropped, so the
            // channel cannot close while it is being read; never return.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local)
    }
}

#[cfg(test)]
mod tests;
