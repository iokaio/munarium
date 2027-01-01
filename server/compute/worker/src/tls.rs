// SPDX-License-Identifier: Apache-2.0
//! Chain, usage and signature verification stay with rustls. Also require
//! an exact DNS SAN for the configured Server, even under a shared CA.
use crate::{metrics::Metrics, Error};
use std::{
    collections::BTreeMap,
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    net::{lookup_host, TcpListener, TcpSocket, TcpStream},
    sync::{mpsc, OwnedSemaphorePermit, Semaphore},
    time::{sleep_until, timeout, Instant},
};
use tokio_rustls::{
    rustls::{
        self,
        client::danger::HandshakeSignatureValid,
        pki_types::{CertificateDer, DnsName, ServerName, UnixTime},
        server::{
            danger::{ClientCertVerified, ClientCertVerifier},
            WebPkiClientVerifier,
        },
        DigitallySignedStruct, DistinguishedName, RootCertStore, ServerConfig, SignatureScheme,
    },
    server::TlsStream,
    TlsAcceptor,
};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

/// Connections that have not proved who they are. Each costs a descriptor and
/// the state of one handshake, so their number is fixed.
const UNFINISHED: usize = 64;
/// An unfinished handshake ends after this time.
const HANDSHAKE: Duration = Duration::from_secs(3);
/// No handshake is removed before this time, so that a caller who answers at
/// once can finish however fast others connect. All places turn over within
/// it: 500 waiting connections are accepted in 0.4 seconds.
const AT_LEAST: Duration = Duration::from_millis(50);

/// Connections that the kernel has accepted and the worker has not. Beyond this
/// the kernel drops new ones, and a caller tries again only after a second.
const WAITING: u32 = 1024;
pub async fn listen(address: String) -> io::Result<TcpListener> {
    let mut result = Err(io::ErrorKind::AddrNotAvailable.into());
    for address in lookup_host(address).await? {
        let socket = match address {
            SocketAddr::V4(_) => TcpSocket::new_v4(),
            SocketAddr::V6(_) => TcpSocket::new_v6(),
        }?;
        // As `TcpListener::bind` does, for a restart on the same port.
        socket.set_reuseaddr(true)?;
        result = socket.bind(address).and_then(|()| socket.listen(WAITING));
        if result.is_ok() {
            break;
        }
    }
    result
}

/// The unfinished handshakes, oldest first. A new connection always gets a
/// place: when all are taken, the oldest one ends, and the new one waits in the
/// listen queue until then. A removed caller that is alive connects again.
struct Unfinished {
    places: Arc<Semaphore>,
    oldest_first: Mutex<BTreeMap<u64, (Instant, CancellationToken)>>,
}
struct Place {
    all: Arc<Unfinished>,
    id: u64,
    /// A newer connection needs this place.
    ended: CancellationToken,
    _permit: OwnedSemaphorePermit,
}
impl Unfinished {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            places: Arc::new(Semaphore::new(UNFINISHED)),
            oldest_first: Mutex::default(),
        })
    }
    fn oldest_first(&self) -> MutexGuard<'_, BTreeMap<u64, (Instant, CancellationToken)>> {
        // Each change is one call on the map, so it is never half done.
        self.oldest_first
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
    async fn oldest_had_its_time(&self) {
        let since = self.oldest_first().first_key_value().map(|(_, v)| v.0);
        if let Some(since) = since {
            sleep_until(since + AT_LEAST).await;
        }
    }
    /// `id` grows with each connection.
    async fn place(self: &Arc<Self>, id: u64) -> Option<Place> {
        let free = self.places.clone().acquire_owned();
        tokio::pin!(free);
        let permit = tokio::select! {
            biased;
            permit = &mut free => permit,
            () = self.oldest_had_its_time() => {
                if let Some((_, (_, oldest))) = self.oldest_first().pop_first() {
                    oldest.cancel();
                }
                // Free once the oldest has closed its socket.
                free.await
            }
        }
        .ok()?;
        let ended = CancellationToken::new();
        self.oldest_first()
            .insert(id, (Instant::now(), ended.clone()));
        Some(Place {
            all: self.clone(),
            id,
            ended,
            _permit: permit,
        })
    }
}
impl Drop for Place {
    fn drop(&mut self) {
        self.all.oldest_first().remove(&self.id);
    }
}

#[derive(Debug)]
struct Identity {
    chain: Arc<dyn ClientCertVerifier>,
    name: DnsName<'static>,
}
impl ClientCertVerifier for Identity {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.chain.root_hint_subjects()
    }
    fn verify_client_cert(
        &self,
        leaf: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let verified = self.chain.verify_client_cert(leaf, intermediates, now)?;
        let wrong = || rustls::Error::InvalidCertificate(rustls::CertificateError::NotValidForName);
        let cert = webpki::EndEntityCert::try_from(leaf).map_err(|_| wrong())?;
        cert.verify_is_valid_for_subject_name(&ServerName::DnsName(self.name.clone()))
            .map_err(|_| wrong())?;
        if !cert
            .valid_dns_names()
            .any(|san| san.eq_ignore_ascii_case(self.name.as_ref()))
        {
            return Err(wrong());
        }
        Ok(verified)
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.chain.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.chain.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.chain.supported_verify_schemes()
    }
}

pub struct Credentials {
    pub ca: PathBuf,
    pub cert: PathBuf,
    pub key: PathBuf,
    pub client_name: String,
}
// A handshake and every stream it creates belong to one credential set.
// A later reload can only shorten that generation's lifetime.
pub(crate) type Rotation = tokio::sync::watch::Receiver<Option<Instant>>;

struct Loaded {
    acceptor: TlsAcceptor,
    ca: Vec<u8>,
    cert: Vec<u8>,
}

fn reload_interval() -> Duration {
    #[cfg(feature = "test-engine")]
    if std::env::var_os("COMPUTE_TEST_FAST_RELOAD").is_some() {
        return Duration::from_millis(100);
    }
    Duration::from_secs(2)
}

impl Credentials {
    async fn load(&self) -> Result<Loaded, Error> {
        let (ca, cert, key) = tokio::try_join!(
            tokio::fs::read(&self.ca),
            tokio::fs::read(&self.cert),
            tokio::fs::read(&self.key)
        )?;
        let mut trust = RootCertStore::empty();
        for c in rustls_pemfile::certs(&mut ca.as_slice()) {
            trust.add(c?)?
        }
        // Match tonic's provider. Revisit together with Server's TLS stack.
        #[expect(
            deprecated,
            reason = "rustls 0.23.49 deprecates ring because it lacks post-quantum algorithms"
        )]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Identity {
            chain: WebPkiClientVerifier::builder_with_provider(Arc::new(trust), provider.clone())
                .build()?,
            name: DnsName::try_from(self.client_name.clone())?,
        };
        let certs = rustls_pemfile::certs(&mut cert.as_slice()).collect::<Result<Vec<_>, _>>()?;
        let key = rustls_pemfile::private_key(&mut key.as_slice())?.ok_or("missing key")?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(Arc::new(verifier))
            .with_single_cert(certs, key)?;
        config.alpn_protocols = vec![b"h2".to_vec()];
        Ok(Loaded {
            acceptor: TlsAcceptor::from(Arc::new(config)),
            ca,
            cert,
        })
    }

    pub(crate) async fn incoming(
        self,
        listener: TcpListener,
        shutdown: CancellationToken,
        metrics: Arc<Metrics>,
    ) -> Result<ReceiverStream<io::Result<(TlsStream<TcpStream>, Rotation)>>, Error> {
        let mut tls = self.load().await?;
        let mut rotation = tokio::sync::watch::Sender::new(None);
        let (tx, rx) = mpsc::channel(16);
        let unfinished = Unfinished::new();
        let mut id = 0;
        tokio::spawn(async move {
            let mut reload = tokio::time::interval(reload_interval());
            loop {
                tokio::select! {
                    _=shutdown.cancelled()=>break,
                    _=reload.tick()=>{
                        // Replace only a complete set. The acceptor is immutable
                        // for an established connection, including an active run.
                        match self.load().await {
                            Ok(next)=>{
                                if next.ca != tls.ca || next.cert != tls.cert {
                                    rotation.send_replace(Some(Instant::now() + super::connection_age()));
                                    rotation = tokio::sync::watch::Sender::new(None);
                                }
                                // Refresh the session cache on every good reload, even
                                // when existing sockets keep the same trust generation.
                                tls = next;
                                metrics.tls(true)
                            }
                            Err(_)=>metrics.tls(false),
                        }
                    }
                    socket=listener.accept()=>{
                        let Ok((tcp,_))=socket else {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue
                        };
                        id+=1;
                        let Some(place)=unfinished.place(id).await else {break};
                        let _ = tcp.set_nodelay(true);
                        let generation = rotation.subscribe();
                        let handshake=timeout(HANDSHAKE,tls.acceptor.accept(tcp));
                        let tx=tx.clone();
                        tokio::spawn(async move{
                            // A handshake that finishes now wins over its removal.
                            let stream=tokio::select!{
                                biased;
                                stream=handshake=>stream,
                                _=place.ended.cancelled()=>return,
                            };
                            // From here on nothing removes this connection.
                            drop(place);
                            if let Ok(Ok(stream))=stream {
                                let _=tx.send(Ok((stream, generation))).await;
                            }
                        });
                    }
                }
            }
        });
        Ok(ReceiverStream::new(rx))
    }
}
