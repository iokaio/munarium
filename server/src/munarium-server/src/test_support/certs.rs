// SPDX-License-Identifier: Apache-2.0
//! Certificates generated for one test run (S-18).
//!
//! A [`RunPki`] holds two certificate authorities: the one a test's client
//! trusts, and a second one it does not. Leaves are issued for the loopback
//! address only, because stubs bind `127.0.0.1` and their URLs use the
//! address literal, so host-name resolution never decides a test.
//!
//! Keys and certificates live in memory only: this module writes no file.
//! A test that needs files, such as a CA bundle setting or a listener's
//! certificate and key, writes the PEM strings to its own temporary
//! directory. None is committed: the private-material scan would flag one.

use rcgen::{
    date_time_ymd, BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// What a stub's leaf certificate is wrong about, if anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeafFault {
    /// Issued by the trusted CA for `127.0.0.1`, valid now.
    None,
    /// Issued by the second CA, which the client does not trust.
    Untrusted,
    /// Trusted and valid, but names only another host.
    WrongName,
    /// Trusted, names the host, and expired in 2001.
    Expired,
    /// Trusted, names the host, and valid only from 2090.
    NotYetValid,
}

/// The name a [`LeafFault::WrongName`] certificate lists instead of the
/// stub's address.
pub(crate) const WRONG_NAME: &str = "wrong-host.test";

struct Ca {
    pem: String,
    issuer: Issuer<'static, KeyPair>,
}

impl Ca {
    fn new(common_name: &str) -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("ca params");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().expect("ca key");
        let cert = params.self_signed(&key).expect("self-signed ca");
        Self {
            pem: cert.pem(),
            issuer: Issuer::new(params, key),
        }
    }
}

/// A leaf certificate and its key, in the forms a listener and a file need.
pub(crate) struct Leaf {
    pub cert_pem: String,
    pub key_pem: String,
    pub chain: Vec<CertificateDer<'static>>,
    pub key_der: Vec<u8>,
}

impl Leaf {
    pub(crate) fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()))
    }
}

/// The two authorities of one run. Generate one per test: generation is
/// cheap and keeps tests independent.
pub(crate) struct RunPki {
    trusted: Ca,
    untrusted: Ca,
}

impl RunPki {
    pub(crate) fn generate() -> Self {
        Self {
            trusted: Ca::new("munarium test run CA"),
            untrusted: Ca::new("munarium test run second CA"),
        }
    }

    /// The trusted CA certificate, as a CA bundle file would hold it.
    pub(crate) fn ca_pem(&self) -> &str {
        &self.trusted.pem
    }

    /// The CA that issues [`LeafFault::Untrusted`] leaves, for a test that
    /// wants to prove that adding it to a bundle makes them acceptable.
    pub(crate) fn untrusted_ca_pem(&self) -> &str {
        &self.untrusted.pem
    }

    /// A leaf for `127.0.0.1` with the given fault.
    pub(crate) fn leaf(&self, fault: LeafFault) -> Leaf {
        let names = match fault {
            LeafFault::WrongName => vec![WRONG_NAME.to_string()],
            _ => vec!["127.0.0.1".to_string(), "localhost".to_string()],
        };
        let mut params = CertificateParams::new(names).expect("leaf params");
        params
            .distinguished_name
            .push(DnType::CommonName, "munarium test stub");
        params.use_authority_key_identifier_extension = true;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
        ];
        match fault {
            LeafFault::Expired => {
                params.not_before = date_time_ymd(2000, 1, 1);
                params.not_after = date_time_ymd(2001, 1, 1);
            }
            LeafFault::NotYetValid => {
                params.not_before = date_time_ymd(2090, 1, 1);
                params.not_after = date_time_ymd(2091, 1, 1);
            }
            _ => {
                params.not_before = date_time_ymd(2020, 1, 1);
                params.not_after = date_time_ymd(2080, 1, 1);
            }
        }
        let ca = match fault {
            LeafFault::Untrusted => &self.untrusted,
            _ => &self.trusted,
        };
        let key = KeyPair::generate().expect("leaf key");
        let cert = params.signed_by(&key, &ca.issuer).expect("signed leaf");
        Leaf {
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
            chain: vec![cert.der().clone()],
            key_der: key.serialize_der(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_run_has_its_own_authorities_and_pem_leaves() {
        let a = RunPki::generate();
        let b = RunPki::generate();
        assert_ne!(a.ca_pem(), b.ca_pem(), "a run's CA is generated for it");
        assert_ne!(a.ca_pem(), a.untrusted_ca_pem());
        for fault in [
            LeafFault::None,
            LeafFault::Untrusted,
            LeafFault::WrongName,
            LeafFault::Expired,
            LeafFault::NotYetValid,
        ] {
            let leaf = a.leaf(fault);
            assert!(leaf.cert_pem.starts_with("-----BEGIN CERTIFICATE-----"));
            assert!(leaf.key_pem.contains("PRIVATE KEY-----"));
            assert_eq!(leaf.chain.len(), 1);
        }
    }
}
