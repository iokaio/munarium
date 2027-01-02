// SPDX-License-Identifier: Apache-2.0

use hickory_resolver::config::LookupIpStrategy;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::{ResolverBuilder, TokioResolver};
use std::net::SocketAddr;
use std::sync::OnceLock;

/// The system DNS servers, queried without musl's combined getaddrinfo.
/// musl parses AAAA first in a combined lookup and caps the result at 48
/// addresses. A large reply retried over TCP can fill that list before
/// musl reads the A records. Pass both families to reqwest for connection
/// fallback and keep the issuer URL's hostname for TLS verification.
#[derive(Debug, Default)]
pub(super) struct IssuerDns(OnceLock<Result<TokioResolver, String>>);

impl IssuerDns {
    fn build(mut builder: ResolverBuilder<TokioRuntimeProvider>) -> Result<TokioResolver, String> {
        builder.options_mut().ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
        builder
            .build()
            .map_err(|_| "issuer DNS resolver failed".into())
    }
}

impl reqwest::dns::Resolve for IssuerDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let resolver = self
            .0
            .get_or_init(|| {
                let builder = TokioResolver::builder_tokio()
                    .map_err(|_| "issuer DNS configuration could not be read".to_owned())?;
                Self::build(builder)
            })
            .clone();
        Box::pin(async move {
            let lookup = resolver?.lookup_ip(name.as_str()).await?;
            let mut addresses = lookup
                .into_iter()
                .map(|ip| SocketAddr::new(ip, 0))
                .peekable();
            if addresses.peek().is_none() {
                return Err("issuer DNS returned no addresses".into());
            }
            Ok(Box::new(addresses) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console_oidc::tests::Issuer;
    use crate::console_oidc::{issuer_client_builder, Verifier};
    use crate::test_support::certs::{RunPki, WRONG_NAME};
    use crate::test_support::stubs::{Reply, Stub, Transport};
    use hickory_resolver::config::{NameServerConfig, ResolverConfig};
    use hickory_resolver::proto::{
        op::Message,
        rr::{
            rdata::{A, AAAA},
            RData, Record, RecordType,
        },
    };
    use munarium_providers::outbound::OutboundPolicy;
    use serde_json::json;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UdpSocket};

    fn dns_reply(query: &[u8], truncated: bool) -> Vec<u8> {
        let request = Message::from_vec(query).unwrap();
        let query = &request.queries[0];
        assert_eq!(query.name.to_ascii(), format!("{WRONG_NAME}."));
        let mut response = Message::response(request.metadata.id, request.metadata.op_code);
        response.add_query(query.clone());
        response.metadata.truncation = truncated;
        if !truncated {
            match query.query_type {
                RecordType::A => {
                    for ip in [Ipv4Addr::new(127, 0, 0, 2), Ipv4Addr::LOCALHOST] {
                        response.add_answer(Record::from_rdata(
                            query.name.clone(),
                            60,
                            RData::A(A(ip)),
                        ));
                    }
                }
                RecordType::AAAA => {
                    for suffix in 1..=64 {
                        let ip = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, suffix);
                        response.add_answer(Record::from_rdata(
                            query.name.clone(),
                            60,
                            RData::AAAA(AAAA(ip)),
                        ));
                    }
                }
                _ => panic!("unexpected DNS query"),
            }
        }
        response.to_vec().unwrap()
    }

    /// Windows reserves ranges of ports for TCP or UDP alone and gives out
    /// free ports in order. So another port for the same protocol can be in
    /// the same range. Let the two protocols choose in turn.
    async fn sockets_on_one_port() -> (TcpListener, UdpSocket) {
        let free = "127.0.0.1:0";
        let mut refused = Vec::new();
        for _ in 0..5 {
            let tcp = TcpListener::bind(free).await.unwrap();
            match UdpSocket::bind(tcp.local_addr().unwrap()).await {
                Ok(udp) => return (tcp, udp),
                Err(error) => refused.push(error),
            }
            let udp = UdpSocket::bind(free).await.unwrap();
            match TcpListener::bind(udp.local_addr().unwrap()).await {
                Ok(tcp) => return (tcp, udp),
                Err(error) => refused.push(error),
            }
        }
        panic!("no port was free for both TCP and UDP: {refused:?}");
    }

    #[tokio::test]
    async fn discovery_and_keys_fall_back_with_a_large_dual_stack_dns_reply() {
        let (tcp, udp) = sockets_on_one_port().await;
        let address = tcp.local_addr().unwrap();
        tokio::spawn(async move {
            let mut request = [0; 4096];
            loop {
                let (size, peer) = udp.recv_from(&mut request).await.unwrap();
                let reply = dns_reply(&request[..size], true);
                udp.send_to(&reply, peer).await.unwrap();
            }
        });
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = tcp.accept().await.unwrap();
                tokio::spawn(async move {
                    while let Ok(size) = stream.read_u16().await {
                        let mut request = vec![0; usize::from(size)];
                        stream.read_exact(&mut request).await.unwrap();
                        let reply = dns_reply(&request, false);
                        stream
                            .write_u16(reply.len().try_into().unwrap())
                            .await
                            .unwrap();
                        stream.write_all(&reply).await.unwrap();
                    }
                });
            }
        });

        let mut nameserver = NameServerConfig::udp_and_tcp(address.ip());
        for connection in &mut nameserver.connections {
            connection.port = address.port();
        }
        let builder = TokioResolver::builder_with_config(
            ResolverConfig::from_name_servers(vec![nameserver]),
            TokioRuntimeProvider::default(),
        );
        let dns = IssuerDns(OnceLock::from(IssuerDns::build(builder)));
        let resolved: Vec<_> =
            reqwest::dns::Resolve::resolve(&dns, format!("{WRONG_NAME}.").parse().unwrap())
                .await
                .unwrap()
                .collect();
        assert_eq!(
            resolved.iter().filter(|address| address.is_ipv4()).count(),
            2
        );
        assert_eq!(
            resolved.iter().filter(|address| address.is_ipv6()).count(),
            64
        );
        assert_eq!(
            resolved[0].ip(),
            std::net::IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2))
        );

        let pki = RunPki::generate();
        // This transport's certificate names WRONG_NAME. Use that name
        // rather than the stub's IP so TLS verifies the original hostname.
        let stub = Stub::start(&pki, Transport::NameMismatch).await;
        let issuer_url = stub.url().replace("127.0.0.1", WRONG_NAME);
        let issuer = Issuer::start().await;
        stub.set(
            "GET",
            "/.well-known/openid-configuration",
            Reply::Json(
                200,
                json!({
                    "issuer": issuer_url,
                    "jwks_uri": format!("{issuer_url}/keys"),
                }),
            ),
        );
        stub.set("GET", "/keys", Reply::Json(200, issuer.keys.clone()));
        let policy = OutboundPolicy::required()
            .with_bundle_pem(pki.ca_pem().as_bytes())
            .unwrap();
        let mut verifier =
            Verifier::new(issuer_url.clone(), "console-test".into(), None, &policy).unwrap();
        verifier.client = issuer_client_builder(&policy, dns)
            .no_proxy()
            .build()
            .unwrap();
        let mut claims = issuer.claims("alice");
        claims["iss"] = json!(issuer_url);
        let verified = verifier
            .verify(&issuer.sign(&claims, "issuer-key"))
            .await
            .unwrap();
        assert_eq!(verified.sub, "alice");
        assert_eq!(stub.seen().len(), 2, "verified discovery and JWKS requests");
    }
}
