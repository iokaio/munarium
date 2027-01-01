// SPDX-License-Identifier: Apache-2.0
//! Outbound transport: which schemes Matrix may call, and which authorities
//! it trusts when it does.
//!
//! One value, [`OutboundTls`], built once at startup from
//! `MUNARIUM_MATRIX_OUTBOUND_TLS` and `MUNARIUM_MATRIX_CA_BUNDLE_FILE`, and
//! the only place a client to Munarium Server or to the operator issuer is
//! built from. The rules it carries:
//!
//! - **`required` (the default)**: every target must be `https://`. An
//!   `http://` address is refused when configuration is read, and the client
//!   it builds is HTTPS-only, so a redirect to `http://` fails rather than
//!   downgrading.
//! - **`optional`**: an `http://` target is accepted as written. It relaxes
//!   the scheme and nothing else: an `https://` target is still verified in
//!   full. There is no loopback exception and no way to skip verification.
//! - **Trust anchors** are the compiled-in public roots plus the bundle. The
//!   chain and the host name are what rustls verifies when nothing turns
//!   them off, and nothing here does.

use std::fmt;

/// `MUNARIUM_MATRIX_OUTBOUND_TLS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundPolicy {
    /// Every target must be `https://`.
    Required,
    /// An `http://` target is accepted, by explicit setting.
    Optional,
}

impl OutboundPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            OutboundPolicy::Required => "required",
            OutboundPolicy::Optional => "optional",
        }
    }
}

/// The outbound rule and the extra trust anchors. Holds only public
/// certificates, as DER, so it compares and prints without a secret.
#[derive(Clone, PartialEq, Eq)]
pub struct OutboundTls {
    policy: OutboundPolicy,
    ca_bundle_file: Option<String>,
    anchors: Vec<Vec<u8>>,
}

impl fmt::Debug for OutboundTls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboundTls")
            .field("policy", &self.policy)
            .field("ca_bundle_file", &self.ca_bundle_file)
            .field("anchors", &self.anchors.len())
            .finish()
    }
}

impl OutboundTls {
    /// HTTPS only, the built-in public roots only. The default.
    pub fn required() -> Self {
        Self {
            policy: OutboundPolicy::Required,
            ca_bundle_file: None,
            anchors: Vec::new(),
        }
    }

    /// The explicit opt-out: `http://` targets are accepted as written.
    pub fn optional() -> Self {
        Self {
            policy: OutboundPolicy::Optional,
            ..Self::required()
        }
    }

    /// Extra DER trust anchors for clients that use TLS directly.
    pub fn extra_anchors(&self) -> &[Vec<u8>] {
        &self.anchors
    }

    pub fn policy(&self) -> OutboundPolicy {
        self.policy
    }

    /// The bundle's path as configured, for display. Never its contents.
    pub fn ca_bundle_file(&self) -> Option<&str> {
        self.ca_bundle_file.as_deref()
    }

    /// Read `MUNARIUM_MATRIX_CA_BUNDLE_FILE`. A bundle that is set but
    /// missing, unreadable, empty or not PEM is an error naming the setting.
    pub fn with_ca_bundle_file(self, path: &str) -> Result<Self, String> {
        let pem = std::fs::read(path)
            .map_err(|e| format!("MUNARIUM_MATRIX_CA_BUNDLE_FILE {path}: {e}"))?;
        self.with_ca_bundle_pem(path, &pem)
    }

    /// As [`Self::with_ca_bundle_file`], from bytes already read. `path` is
    /// used only in messages and for display.
    pub fn with_ca_bundle_pem(mut self, path: &str, pem: &[u8]) -> Result<Self, String> {
        use rustls_pki_types::pem::PemObject as _;
        let mut anchors = Vec::new();
        for item in rustls_pki_types::CertificateDer::pem_slice_iter(pem) {
            let cert = item.map_err(|_| {
                format!("MUNARIUM_MATRIX_CA_BUNDLE_FILE {path}: not a valid PEM certificate bundle")
            })?;
            anchors.push(cert.as_ref().to_vec());
        }
        if anchors.is_empty() {
            return Err(format!(
                "MUNARIUM_MATRIX_CA_BUNDLE_FILE {path}: contains no PEM certificate"
            ));
        }
        self.ca_bundle_file = Some(path.to_string());
        self.anchors = anchors;
        // Each anchor must parse as a certificate, which building a client
        // checks; a bundle that would only fail at the first call is refused
        // now.
        self.client_builder().build().map_err(|_| {
            format!(
                "MUNARIUM_MATRIX_CA_BUNDLE_FILE {path}: a certificate in the bundle does not parse"
            )
        })?;
        Ok(self)
    }

    /// Check one configured address against the rule. `setting` names the
    /// variable in the message; the URL itself is never echoed, because an
    /// issuer URL can carry a tenant id.
    pub fn check_url(&self, setting: &str, url: &str) -> Result<(), String> {
        let parsed =
            reqwest::Url::parse(url.trim()).map_err(|e| format!("{setting} is not a URL: {e}"))?;
        match (parsed.scheme(), self.policy) {
            ("https", _) | ("http", OutboundPolicy::Optional) => Ok(()),
            ("http", OutboundPolicy::Required) => Err(format!(
                "{setting} is an http:// address and MUNARIUM_MATRIX_OUTBOUND_TLS is required (the default): \
                 use an https:// address, or set MUNARIUM_MATRIX_OUTBOUND_TLS=optional to accept plain HTTP explicitly"
            )),
            (other, _) => Err(format!(
                "{setting} must be an https:// address, got scheme '{other}'"
            )),
        }
    }

    /// The one builder every outbound client to Server or the issuer starts
    /// from: TLS 1.2 or later, the built-in roots plus the bundle,
    /// HTTPS-only unless the policy is `optional`, and no redirects.
    ///
    /// Every client built here carries a credential (the Server bearer) or
    /// fetches keys that decide who is trusted, so a redirect is an answer,
    /// not a pointer: following one would resend the bearer to wherever the
    /// `Location` names, including an `http://` address under `optional`.
    /// Callers add timeouts and protocol choices; none of them can add a way
    /// around verification, because this crate never calls one.
    pub fn client_builder(&self) -> reqwest::ClientBuilder {
        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .https_only(self.policy == OutboundPolicy::Required)
            .redirect(reqwest::redirect::Policy::none());
        for der in &self.anchors {
            if let Ok(cert) = reqwest::Certificate::from_der(der) {
                builder = builder.add_root_certificate(cert);
            }
        }
        builder
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_refuses_http_and_names_the_opt_out() {
        let err = OutboundTls::required()
            .check_url("MUNARIUM_MATRIX_SERVER_URL", "http://server.example:8080")
            .unwrap_err();
        assert!(err.contains("MUNARIUM_MATRIX_SERVER_URL"), "{err}");
        assert!(
            err.contains("MUNARIUM_MATRIX_OUTBOUND_TLS=optional"),
            "{err}"
        );
        assert!(
            !err.contains("server.example"),
            "the URL is not echoed: {err}"
        );
    }

    #[test]
    fn required_has_no_loopback_exception() {
        for url in [
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://[::1]:8080",
        ] {
            assert!(
                OutboundTls::required().check_url("X", url).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn optional_relaxes_the_scheme_and_nothing_else() {
        let optional = OutboundTls::optional();
        assert!(optional.check_url("X", "http://server.example").is_ok());
        assert!(optional.check_url("X", "https://server.example").is_ok());
        assert!(optional.check_url("X", "ftp://server.example").is_err());
        assert!(optional.check_url("X", "not a url").is_err());
    }

    #[test]
    fn a_bundle_must_hold_at_least_one_pem_certificate() {
        for (bytes, why) in [
            (&b""[..], "empty"),
            (&b"just some text\n"[..], "not PEM"),
            (
                &b"-----BEGIN CERTIFICATE-----\nnot base64 at all!\n-----END CERTIFICATE-----\n"[..],
                "bad body",
            ),
        ] {
            let err = OutboundTls::required()
                .with_ca_bundle_pem("/b.pem", bytes)
                .unwrap_err();
            assert!(
                err.contains("MUNARIUM_MATRIX_CA_BUNDLE_FILE"),
                "{why}: {err}"
            );
        }
        let err = OutboundTls::required()
            .with_ca_bundle_file("Z:/no/such/bundle.pem")
            .unwrap_err();
        assert!(err.contains("MUNARIUM_MATRIX_CA_BUNDLE_FILE"), "{err}");
    }
}
