// SPDX-License-Identifier: Apache-2.0
//! A configured endpoint is visible even during a worker outage.
use crate::mcp::McpSettings;
use std::time::Duration;
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};

#[derive(Clone)]
pub(crate) struct Connection {
    #[cfg(test)]
    pub(crate) rotation: Option<std::time::Duration>,
    pub(crate) queue: super::queue_settings::QueueSettings,
    pub(super) files: [String; 4],
    /// The operator allows tables above the standard limits.
    pub(crate) large: bool,
    #[cfg(test)]
    pub(crate) test_channel: Option<tonic::transport::Channel>,
}
impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("configured compute endpoint")
    }
}

const KEYS: [&str; 4] = [
    "MUNARIUM_COMPUTE_URL",
    "MUNARIUM_COMPUTE_CA_FILE",
    "MUNARIUM_COMPUTE_CERT_FILE",
    "MUNARIUM_COMPUTE_KEY_FILE",
];

const LARGE: &str = "MUNARIUM_COMPUTE_LARGE";

impl Connection {
    pub(crate) fn from_lookup(
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, String> {
        let large = match get(LARGE).as_deref() {
            None | Some("disabled") => false,
            Some("enabled") => true,
            Some(_) => return Err(format!("{LARGE} must be enabled or disabled")),
        };
        let queue = super::queue_settings::QueueSettings::read(&get)?;
        let settings = KEYS.map(get);
        if settings.iter().all(Option::is_none) && !large {
            return Ok(None);
        }
        let missing: Vec<_> = KEYS
            .iter()
            .zip(&settings)
            .filter_map(|(k, v)| v.is_none().then_some(*k))
            .collect();
        let [Some(url), Some(ca), Some(cert), Some(key)] = settings else {
            return Err(format!(
                "Compute requires all four settings. Missing {}",
                missing.join(", ")
            ));
        };
        let connection = Self {
            #[cfg(test)]
            rotation: None,
            queue,
            files: [url, ca, cert, key],
            large,
            #[cfg(test)]
            test_channel: None,
        };
        connection.endpoint()?;
        Ok(Some(connection))
    }

    /// Parse each new file set as one unit. A rotation in progress may
    /// temporarily refuse a call, never fall back to plaintext.
    pub(super) fn endpoint(&self) -> Result<Endpoint, String> {
        self.dial(None).map(|(endpoint, _)| endpoint)
    }

    pub(super) fn dial(
        &self,
        address: Option<std::net::SocketAddr>,
    ) -> Result<(Endpoint, [u8; 32]), String> {
        let [url, ca, cert, key] = &self.files;
        let endpoint =
            Endpoint::from_shared(url.clone()).map_err(|_| "invalid MUNARIUM_COMPUTE_URL")?;
        let uri = endpoint.uri();
        if uri.scheme_str() != Some("https")
            || uri.host().is_none()
            || uri.path() != "/"
            || uri.query().is_some()
            || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        {
            return Err("MUNARIUM_COMPUTE_URL must be an HTTPS origin without credentials".into());
        }
        let read =
            |path: &str, k: &str| std::fs::read(path).map_err(|_| format!("cannot read {k}"));
        use sha2::{Digest, Sha256};
        let ca = read(ca, KEYS[1])?;
        let cert = read(cert, KEYS[2])?;
        let key = read(key, KEYS[3])?;
        // Do not publish a new generation for an empty or broken CA bundle.
        let mut roots = tokio_rustls::rustls::RootCertStore::empty();
        for root in rustls_pemfile::certs(&mut ca.as_slice()) {
            roots
                .add(root.map_err(|_| "invalid compute CA")?)
                .map_err(|_| "invalid compute CA")?;
        }
        if roots.is_empty() {
            return Err("empty compute CA".into());
        }
        let mut digest = Sha256::new();
        for field in [&ca, &cert, &key] {
            digest.update(field.len().to_be_bytes());
            digest.update(field);
        }
        let tls = ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(ca))
            .identity(Identity::from_pem(cert, key));
        // Dial the individual DNS record but authenticate the configured
        // service name. No worker controls the next destination.
        let (endpoint, tls) = if let Some(addr) = address {
            let name = uri
                .host()
                .ok_or("missing compute host")?
                .trim_matches(['[', ']']);
            (
                Endpoint::from_shared(format!("https://{addr}"))
                    .map_err(|_| "invalid compute address")?,
                tls.domain_name(name),
            )
        } else {
            (endpoint, tls)
        };
        let endpoint = endpoint
            .connect_timeout(Duration::from_secs(2))
            .tls_config(tls)
            .map_err(|_| "invalid compute CA, client certificate or private key")?;
        Ok((endpoint, digest.finalize().into()))
    }

    #[cfg(test)]
    pub(crate) fn fixture(channel: tonic::transport::Channel) -> Self {
        Self {
            rotation: None,
            queue: super::queue_settings::QueueSettings {
                waiting: 16,
                tenant: 4,
                token: 1,
                wait_ms: 2500,
                ..super::queue_settings::QueueSettings::read(&|_| None).unwrap()
            },
            files: Default::default(),
            large: false,
            test_channel: Some(channel),
        }
    }
    #[cfg(test)]
    pub(crate) fn with_large(self) -> Self {
        Self {
            large: true,
            ..self
        }
    }
}

// The text block quotes JSON a second time. In the worst case each byte
// requires another backslash. Leave room for the fixed fields, ids and
// protocol wrapper, then check the actual variable coverage before release.
pub(crate) const MIN_REPLY: usize = 3 * super::contract::OUTPUT_BYTES + 8192;
pub(crate) fn check_reply_size(s: &McpSettings) -> Result<(), String> {
    if s.compute.is_some() && s.result_max_bytes < MIN_REPLY {
        return Err(format!(
            "MUNARIUM_MCP_RESULT_MAX_BYTES must be at least {MIN_REPLY} with a compute worker"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absent_incomplete_and_plaintext_settings() {
        assert!(McpSettings::from_lookup(|_| None)
            .unwrap()
            .compute
            .is_none());
        for missing in KEYS {
            let err = McpSettings::from_lookup(|k| {
                (KEYS.contains(&k) && k != missing).then(|| "present".into())
            })
            .unwrap_err();
            assert!(err.contains(missing));
        }
        let err =
            McpSettings::from_lookup(|k| KEYS.contains(&k).then(|| "http://localhost".into()))
                .unwrap_err();
        assert!(err.contains("HTTPS"));
    }
    #[test]
    fn large_setting_is_off_by_default_and_needs_a_worker() {
        let with = |large: &'static str| {
            McpSettings::from_lookup(move |k| (k == LARGE).then(|| large.into())).map(|s| s.compute)
        };
        assert!(with("disabled").unwrap().is_none());
        assert!(with("enabled").unwrap_err().contains(KEYS[0]));
        for wrong in ["true", "Enabled"] {
            assert!(with(wrong).unwrap_err().contains(LARGE), "{wrong:?}");
        }
    }
    #[tokio::test]
    async fn describe_uses_mutual_tls_and_reloads_credentials_for_each_connection() {
        use crate::test_support::certs::{LeafFault, RunPki};
        use munarium_compute_wire::{fake::FakeWorker, v2::queue_server::QueueServer};
        use tokio_stream::wrappers::TcpListenerStream;
        use tonic::transport::{Server, ServerTlsConfig};
        let pki = RunPki::generate();
        let worker = pki.leaf(LeafFault::None);
        let client = rcgen::generate_simple_self_signed(vec!["munarium-server".into()]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let [ca, cert, key] =
            ["ca.pem", "client.pem", "client.key"].map(|name| dir.path().join(name));
        std::fs::write(&ca, pki.ca_pem()).unwrap();
        std::fs::write(&cert, client.cert.pem()).unwrap();
        std::fs::write(&key, client.signing_key.serialize_pem()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(worker.cert_pem, worker.key_pem))
            .client_ca_root(Certificate::from_pem(client.cert.pem()));
        let service = Server::builder()
            .tls_config(tls)
            .unwrap()
            .add_service(QueueServer::new(FakeWorker::default()));
        let task = tokio::spawn(service.serve_with_incoming(TcpListenerStream::new(listener)));
        let setup = |output: usize| {
            McpSettings::from_lookup(|name| match name {
                "MUNARIUM_COMPUTE_URL" => Some(url.clone()),
                "MUNARIUM_COMPUTE_CA_FILE" => Some(ca.display().to_string()),
                "MUNARIUM_COMPUTE_CERT_FILE" => Some(cert.display().to_string()),
                "MUNARIUM_COMPUTE_KEY_FILE" => Some(key.display().to_string()),
                "MUNARIUM_MCP_RESULT_MAX_BYTES" => Some(output.to_string()),
                _ => None,
            })
        };
        assert!(setup(MIN_REPLY - 1)
            .unwrap_err()
            .contains("MUNARIUM_MCP_RESULT_MAX_BYTES"));
        let connection = setup(MIN_REPLY).unwrap().compute.unwrap();
        let version = Some(format!("sha256:{}", "07".repeat(32)));
        assert_eq!(connection.describe().await, version);
        std::fs::write(&ca, pki.untrusted_ca_pem()).unwrap();
        assert!(connection.describe().await.is_none());
        std::fs::write(&ca, pki.ca_pem()).unwrap();
        std::fs::write(&key, "invalid").unwrap();
        assert!(connection.describe().await.is_none());
        std::fs::write(&key, client.signing_key.serialize_pem()).unwrap();
        assert_eq!(connection.describe().await, version);
        task.abort();
    }
    #[tokio::test]
    async fn configured_reply_minimum_is_inclusive() {
        let mut settings = McpSettings {
            compute: Some(Connection::fixture(
                Endpoint::from_static("http://127.0.0.1:1").connect_lazy(),
            )),
            result_max_bytes: MIN_REPLY - 1,
            ..Default::default()
        };
        assert!(check_reply_size(&settings).is_err());
        settings.result_max_bytes += 1;
        assert!(check_reply_size(&settings).is_ok());
    }
}
