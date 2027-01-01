// SPDX-License-Identifier: Apache-2.0
//! One TLS connection per durable batch. No application acknowledgment.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use rustls_pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{rustls, rustls::pki_types::ServerName, TlsConnector};

pub(super) struct Endpoint {
    host: String,
    port: u16,
    name: ServerName<'static>,
    roots: rustls::RootCertStore,
    enterprise: u32,
    identity: Option<(String, String)>,
}

impl Endpoint {
    pub(super) async fn configure(
        dest: &mut Destination,
        policy: &OutboundTls,
    ) -> Result<Self, &'static str> {
        let bad = "syslog requires syslog://host[:port] and a positive enterprise number";
        let enterprise = dest
            .enterprise
            .filter(|p| (1..u32::MAX).contains(p))
            .ok_or(bad)?;
        if dest.credential.is_some()
            || dest.client_certificate.is_some() != dest.client_key.is_some()
        {
            return Err("syslog accepts only a paired client certificate and key");
        }
        let authority = dest.address.strip_prefix("syslog://").ok_or(bad)?;
        if authority.contains(['@', '/', '?', '#', '\\'])
            || authority.ends_with(':')
            || !authority.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(bad);
        }
        let url = reqwest::Url::parse(&dest.address).map_err(|_| bad)?;
        let host = url.host_str().ok_or(bad)?.to_ascii_lowercase();
        let port = url.port().unwrap_or(6514);
        if port == 0 {
            return Err(bad);
        }
        dest.address = format!("syslog://{host}:{port}");
        let host = host.trim_matches(['[', ']']).to_owned();
        let name = ServerName::try_from(host.clone()).map_err(|_| bad)?;
        let mut roots = rustls::RootCertStore::empty();
        for cert in policy.extra_anchors() {
            roots
                .add(CertificateDer::from(cert.clone()))
                .map_err(|_| "invalid syslog CA certificate")?;
        }
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let endpoint = Self {
            host,
            port,
            name,
            roots,
            enterprise,
            identity: dest.client_certificate.take().zip(dest.client_key.take()),
        };
        endpoint
            .connector()
            .await
            .map_err(|_| "invalid syslog client identity")?;
        Ok(endpoint)
    }

    async fn connector(&self) -> Result<TlsConnector, &'static str> {
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|_| "tls")?
        .with_root_certificates(self.roots.clone());
        let tls = match &self.identity {
            Some((cert, key)) => {
                let cert = read_identity(cert).await?;
                let key = read_identity(key).await?;
                let chain = CertificateDer::pem_slice_iter(&cert)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| "credential")?;
                let key = PrivateKeyDer::from_pem_slice(&key).map_err(|_| "credential")?;
                tls.with_client_auth_cert(chain, key)
                    .map_err(|_| "credential")?
            }
            None => tls.with_no_client_auth(),
        };
        Ok(TlsConnector::from(Arc::new(tls)))
    }

    pub(super) async fn send(&self, document: &[u8]) -> Result<i64, &'static str> {
        let connector = self.connector().await?;
        let bytes = frames(document, self.enterprise)?;
        let tcp = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::net::TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| "timeout")?
        .map_err(|_| "network")?;
        let mut tls = connector
            .connect(self.name.clone(), tcp)
            .await
            .map_err(|_| "tls")?;
        tls.write_all(&bytes).await.map_err(|_| "network")?;
        tls.flush().await.map_err(|_| "network")?;
        tls.shutdown().await.map_err(|_| "network")?;
        // Allow a reset or truncated TLS stream to surface after buffered
        // writes. Silence is normal. There is no application acknowledgment.
        match tokio::time::timeout(Duration::from_millis(250), tls.read(&mut [0])).await {
            Ok(Err(_)) => Err("network"),
            Ok(Ok(0)) | Err(_) => Ok(0),
            Ok(Ok(_)) => Err("response"),
        }
    }
}

// The pin binds the enterprise number. Every other variable byte comes
// from the original JSON committed before delivery, including the time.
pub(super) fn frames(document: &[u8], enterprise: u32) -> Result<Vec<u8>, &'static str> {
    #[derive(Deserialize)]
    struct Batch<'a> {
        number: u64,
        previous: &'a str,
        hash: &'a str,
        records: Vec<Stamp>,
    }
    #[derive(Deserialize)]
    struct Stamp {
        at: Option<DateTime<Utc>>,
    }
    let Batch {
        number,
        previous,
        hash,
        records,
    } = serde_json::from_slice(document).map_err(|_| "store")?;
    if [previous, hash]
        .iter()
        .any(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("store");
    }
    let time = records
        .first()
        .and_then(|r| r.at)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
        .filter(|s| s.len() == 27)
        .unwrap_or_else(|| "-".into());
    // 1200 raw octets become 1600 in base64. Even the longest header
    // fits the remaining 448 octets of RFC 5425's mandatory receive size.
    let chunks = document.chunks(1200);
    let total = chunks.len();
    let mut out = String::new();
    for (i, chunk) in chunks.enumerate() {
        let position = i + 1;
        let body = STANDARD.encode(chunk);
        let message = format!(
            r#"<134>1 {time} - munarium - audit [munarium@{enterprise} number="{number}" position="{position}" total="{total}" previous="{previous}" hash="{hash}"] {body}"#
        );
        out.push_str(&message.len().to_string());
        out.push(' ');
        out.push_str(&message);
    }
    Ok(out.into_bytes())
}

async fn read_identity(path: &str) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .map_err(|_| "credential")?
        .take(65537)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "credential")?;
    if bytes.len() > 65536 {
        return Err("credential");
    }
    Ok(bytes)
}
