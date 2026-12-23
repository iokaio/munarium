// SPDX-License-Identifier: Apache-2.0
//! Trust configuration shared by the conformance REST and gRPC callers.

use munarium_matrix_server_client::OutboundTls;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};

struct Transport {
    outbound: OutboundTls,
    ca_pem: Option<Vec<u8>>,
}

impl Transport {
    fn load() -> Self {
        munarium_matrix_adapter::install_crypto_provider();
        let mut outbound = OutboundTls::optional();
        let ca_pem = std::env::var_os("MUNARIUM_MATRIX_CA_BUNDLE_FILE").map(|path| {
            let pem = std::fs::read(&path)
                .unwrap_or_else(|error| panic!("MUNARIUM_MATRIX_CA_BUNDLE_FILE: {error}"));
            (path, pem)
        });
        if let Some((path, pem)) = &ca_pem {
            outbound = outbound
                .with_ca_bundle_pem(&path.to_string_lossy(), pem)
                .expect("Matrix CA bundle");
        }
        Self {
            outbound,
            ca_pem: ca_pem.map(|(_, pem)| pem),
        }
    }
}

pub(crate) fn http_client() -> reqwest::Client {
    // Console scenarios assert redirects as responses, and these callers
    // carry credentials. Use the shared no-redirect policy for every request.
    Transport::load()
        .outbound
        .client_builder()
        .build()
        .expect("Matrix conformance HTTP client")
}

pub(crate) fn grpc_endpoint(url: &str) -> Endpoint {
    let transport = Transport::load();
    let endpoint = Channel::from_shared(url.to_string()).expect("a valid Matrix gRPC URL");
    if endpoint.uri().scheme_str() != Some("https") {
        return endpoint;
    }

    let mut tls = ClientTlsConfig::new().with_native_roots();
    if let Some(pem) = transport.ca_pem {
        tls = tls.ca_certificate(Certificate::from_pem(pem));
    }
    endpoint.tls_config(tls).expect("Matrix gRPC TLS config")
}
