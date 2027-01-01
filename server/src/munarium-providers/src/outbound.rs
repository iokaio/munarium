// SPDX-License-Identifier: Apache-2.0
//! Outbound TLS policy and the one client builder (Munarium 1.6.0, S-22).
//!
//! Every call between the products is HTTPS unless the calling container says
//! otherwise. Two settings decide it:
//!
//! - `MUNARIUM_OUTBOUND_TLS`: `required` (the default) or `optional`. With
//!   `required`, a Matrix or `openai-compatible` target must be `https://`;
//!   an `http://` target is refused before any connection is made, and the
//!   client is HTTPS-only. `optional` accepts an `http://` target as written
//!   and relaxes nothing else: an `https://` target is verified in full.
//!   Under either setting a governed client follows no redirect, so an
//!   `https://` call is never downgraded to `http://`.
//! - `MUNARIUM_CA_BUNDLE_FILE`: a PEM file of extra trust anchors, added to
//!   the compiled-in public roots. Set but missing, unreadable or empty is a
//!   configuration error.
//!
//! There is no skip-verification mode and no loopback exception. The chain
//! and the host name are verified by rustls, and nothing here turns either
//! off; a source test fails if a reqwest `danger_*` verification bypass appears
//! anywhere in the workspace.
//!
//! [`OutboundPolicy::client_builder`] is the only place a Matrix, inference
//! or issuer client is built. [`tls_reason`] maps a transport error onto the
//! fixed reasons the console and the inference path report, taken from the
//! rustls error in the source chain and never from the peer's text.

use std::error::Error as StdError;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// The environment setting that selects the outbound rule.
pub const OUTBOUND_TLS_ENV: &str = "MUNARIUM_OUTBOUND_TLS";
/// The environment setting that names the extra trust anchors.
pub const CA_BUNDLE_ENV: &str = "MUNARIUM_CA_BUNDLE_FILE";

/// Whether an `http://` target is accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboundTls {
    /// Every governed target must be `https://`. The default.
    Required,
    /// An `http://` target is accepted, by explicit setting.
    Optional,
}

impl OutboundTls {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
        }
    }
}

/// The outbound rule of one process: the scheme rule and the trust anchors.
#[derive(Clone)]
pub struct OutboundPolicy {
    tls: OutboundTls,
    roots: Arc<[reqwest::Certificate]>,
    extra_tls_roots: rustls::RootCertStore,
    bundle: Option<PathBuf>,
}

impl fmt::Debug for OutboundPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the certificates themselves; the path and the count only.
        f.debug_struct("OutboundPolicy")
            .field("tls", &self.tls)
            .field("bundle", &self.bundle)
            .field("extra_roots", &self.roots.len())
            .finish()
    }
}

impl Default for OutboundPolicy {
    fn default() -> Self {
        Self::required()
    }
}

/// A plain `http://` target refused under `MUNARIUM_OUTBOUND_TLS=required`.
/// Names the target, the setting and the opt-out. No connection was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaintextRefused {
    target: String,
}

impl PlaintextRefused {
    /// What was refused: a setting name or a description of the target.
    pub fn target(&self) -> &str {
        &self.target
    }
}

impl fmt::Display for PlaintextRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is a plain http:// address and {OUTBOUND_TLS_ENV} is required: \
             use an https:// address, or set {OUTBOUND_TLS_ENV}=optional to accept plain HTTP explicitly",
            self.target
        )
    }
}

impl StdError for PlaintextRefused {}

impl OutboundPolicy {
    /// HTTPS required, the built-in public roots only. The default.
    pub fn required() -> Self {
        Self {
            tls: OutboundTls::Required,
            roots: Arc::from(Vec::new()),
            extra_tls_roots: rustls::RootCertStore::empty(),
            bundle: None,
        }
    }

    /// The explicit plaintext opt-out (`MUNARIUM_OUTBOUND_TLS=optional`),
    /// with the built-in public roots only. A test that points a client at
    /// a plain `http://` stub passes this; it does not change the default.
    pub fn plaintext_allowed() -> Self {
        Self {
            tls: OutboundTls::Optional,
            ..Self::required()
        }
    }

    pub fn tls(&self) -> OutboundTls {
        self.tls
    }

    pub fn allows_plaintext(&self) -> bool {
        self.tls == OutboundTls::Optional
    }

    /// The configured bundle path, if any. The contents are never shown.
    pub fn bundle_path(&self) -> Option<&Path> {
        self.bundle.as_deref()
    }

    /// How many extra trust anchors the bundle added.
    pub fn extra_root_count(&self) -> usize {
        self.roots.len()
    }

    /// The same extra anchors for non-HTTP TLS connections. The caller
    /// adds its public roots. Do not reopen the bundle after startup.
    pub fn extra_tls_roots(&self) -> rustls::RootCertStore {
        self.extra_tls_roots.clone()
    }

    /// Read both settings from the process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Read both settings through `lookup`. An empty value is unset.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());
        let tls = match get(OUTBOUND_TLS_ENV).as_deref().map(str::trim) {
            None | Some("required") => OutboundTls::Required,
            Some("optional") => OutboundTls::Optional,
            Some(other) => {
                return Err(format!(
                    "{OUTBOUND_TLS_ENV} must be required|optional, got '{other}'"
                ))
            }
        };
        let policy = Self {
            tls,
            ..Self::required()
        };
        match get(CA_BUNDLE_ENV) {
            None => Ok(policy),
            Some(path) => {
                let path = PathBuf::from(path.trim());
                // The kind of the I/O error, never the file's contents.
                let pem = std::fs::read(&path).map_err(|e| {
                    format!(
                        "{CA_BUNDLE_ENV} is set but {} cannot be read ({})",
                        path.display(),
                        e.kind()
                    )
                })?;
                let mut policy = policy
                    .with_bundle_pem(&pem)
                    .map_err(|e| format!("{CA_BUNDLE_ENV} {}: {e}", path.display()))?;
                policy.bundle = Some(path);
                Ok(policy)
            }
        }
    }

    /// Add the certificates of a PEM bundle as trust anchors. An empty
    /// bundle, or one a TLS client cannot load, is an error.
    pub fn with_bundle_pem(mut self, pem: &[u8]) -> Result<Self, String> {
        let certs = reqwest::Certificate::from_pem_bundle(pem)
            .map_err(|_| "is not a PEM certificate bundle".to_string())?;
        if certs.is_empty() {
            return Err("contains no PEM certificates".into());
        }
        // Load them into a client now, so a certificate rustls cannot use as
        // a trust anchor fails startup rather than the first call.
        let mut probe = reqwest::Client::builder();
        for c in &certs {
            probe = probe.add_root_certificate(c.clone());
        }
        probe
            .build()
            .map_err(|_| "contains a certificate that cannot be used as a trust anchor")?;
        use rustls::pki_types::{pem::PemObject, CertificateDer};
        for cert in CertificateDer::pem_slice_iter(pem) {
            self.extra_tls_roots
                .add(cert.map_err(|_| "invalid certificate")?)
                .map_err(|_| "invalid trust anchor")?;
        }
        let mut roots: Vec<reqwest::Certificate> = self.roots.iter().cloned().collect();
        roots.extend(certs);
        self.roots = Arc::from(roots);
        Ok(self)
    }

    /// Check a governed target's scheme. `what` names it in the refusal: a
    /// setting name such as `MUNARIUM_MATRIX_BASE_URL`, or a description.
    ///
    /// `https` is accepted. `http` is accepted only with `optional`. Any
    /// other scheme, or a value that is not a URL, is refused either way.
    pub fn check_target(&self, what: &str, url: &str) -> Result<(), String> {
        let parsed =
            reqwest::Url::parse(url).map_err(|_| format!("{what} must be an https:// URL"))?;
        match parsed.scheme() {
            "https" => Ok(()),
            "http" if self.allows_plaintext() => Ok(()),
            "http" => Err(PlaintextRefused {
                target: what.to_string(),
            }
            .to_string()),
            _ => Err(format!("{what} must be an https:// URL")),
        }
    }

    /// The call-time form of [`check_target`](Self::check_target): `Err`
    /// only for a plain `http://` target under `required`, so the caller can
    /// record the "plaintext refused" reason. Nothing is connected.
    pub fn refuse_plaintext(&self, what: &str, url: &str) -> Result<(), PlaintextRefused> {
        let plain = reqwest::Url::parse(url)
            .map(|u| u.scheme() == "http")
            .unwrap_or(false);
        if plain && !self.allows_plaintext() {
            return Err(PlaintextRefused {
                target: what.to_string(),
            });
        }
        Ok(())
    }

    /// The client builder for every governed target: Matrix, `openai-compatible`
    /// endpoints and the operator issuer. The bundle's roots are added to the
    /// built-in ones, and with `required` the client is HTTPS-only, so an
    /// `http://` URL fails without a request.
    ///
    /// Redirects are never followed, whatever the setting. reqwest keeps the
    /// `Authorization` header when a redirect changes only the scheme, so
    /// under `optional` an `https://` call redirected to `http://` on the same
    /// host and port would send the bearer in clear text. A redirect answer is
    /// returned to the caller as a response instead. The caller adds its own
    /// timeouts and must not replace the redirect policy.
    pub fn client_builder(&self) -> reqwest::ClientBuilder {
        self.trust_builder()
            .https_only(!self.allows_plaintext())
            .redirect(reqwest::redirect::Policy::none())
    }

    /// The trust anchors with no scheme rule: for provider kinds the outbound
    /// rule does not reach in 1.6.0 (Ollama and the cloud provider APIs). A
    /// bundle still adds trust; nothing is verified less.
    ///
    /// Redirects are not followed here either. These clients carry
    /// credentials (`Authorization: Bearer`, `x-api-key`) to configurable
    /// endpoints, and a followed redirect could take them to another host or
    /// to plain HTTP. A redirect answer is returned as the response.
    pub fn trust_builder(&self) -> reqwest::ClientBuilder {
        let mut builder = reqwest::Client::builder()
            .tls_built_in_root_certs(true)
            .redirect(reqwest::redirect::Policy::none());
        for c in self.roots.iter() {
            builder = builder.add_root_certificate(c.clone());
        }
        builder
    }
}

static INSTALLED: OnceLock<OutboundPolicy> = OnceLock::new();

/// Record the process's policy at composition. The first install wins; a
/// later one is ignored and reported as `false`.
///
/// Why one process-wide copy is safe: it is read only by [`trust_builder`]
/// for the provider kinds outside the outbound rule (Ollama and the cloud
/// provider APIs), whose constructors take no policy. It adds trust anchors
/// and never a scheme rule, so it cannot relax or tighten what a governed
/// client accepts: every Matrix and `openai-compatible` client takes its
/// policy explicitly from its own `Config`. Both settings are read once from
/// the process environment, so a server process composes one `AppState` with
/// one bundle. A second composition with a different bundle (only tests do
/// this) keeps the first bundle for those provider kinds; the caller is told
/// through the `false` return and logs it.
///
/// [`trust_builder`]: OutboundPolicy::trust_builder
pub fn install(policy: OutboundPolicy) -> bool {
    INSTALLED.set(policy).is_ok()
}

/// The startup warning for `MUNARIUM_OUTBOUND_TLS=optional`, or `None` under
/// `required`.
pub fn optional_tls_warning(policy: &OutboundPolicy) -> Option<&'static str> {
    policy.allows_plaintext().then_some(concat!(
        "outbound TLS is optional by explicit setting: plain http:// Matrix and ",
        "openai-compatible addresses are accepted and their credentials travel ",
        "unencrypted; https:// targets are still verified in full",
    ))
}

/// The installed policy, or the default (HTTPS required, built-in roots).
pub fn installed() -> OutboundPolicy {
    INSTALLED.get().cloned().unwrap_or_default()
}

/// Why a TLS connection failed, from the rustls error. The fixed vocabulary
/// of the console's unreachable state and of recorded inference reasons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsReason {
    /// No path from the peer's certificate to a trust anchor.
    NotTrusted,
    /// The host name used is not in the certificate.
    NameMismatch,
    /// The certificate is past its validity dates.
    Expired,
    /// The certificate is not yet valid.
    NotYetValid,
    /// Any other handshake failure, including a plaintext peer behind an
    /// `https://` URL.
    HandshakeFailed,
    /// An `http://` target under `required`. No connection was attempted.
    PlaintextRefused,
}

impl TlsReason {
    /// The words shown to an operator.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotTrusted => "certificate not trusted",
            Self::NameMismatch => "certificate name mismatch",
            Self::Expired => "certificate expired",
            Self::NotYetValid => "certificate not yet valid",
            Self::HandshakeFailed => "TLS handshake failed",
            Self::PlaintextRefused => "plaintext refused",
        }
    }

    /// A stable machine code, for recorded reasons and metrics labels.
    pub fn code(self) -> &'static str {
        match self {
            Self::NotTrusted => "tls_not_trusted",
            Self::NameMismatch => "tls_name_mismatch",
            Self::Expired => "tls_expired",
            Self::NotYetValid => "tls_not_yet_valid",
            Self::HandshakeFailed => "tls_handshake_failed",
            Self::PlaintextRefused => "plaintext_refused",
        }
    }
}

impl fmt::Display for TlsReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Map a transport error to a [`TlsReason`] by walking its source chain to
/// the rustls error. `None` when the failure is not a TLS failure (a refused
/// connection, a timeout, a status), which the caller reports as it does
/// today.
///
/// `std::io::Error::source` skips the error it wraps, so each I/O error in
/// the chain is opened with `get_ref` as well.
pub fn tls_reason(err: &(dyn StdError + 'static)) -> Option<TlsReason> {
    let mut next: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(e) = next {
        if e.downcast_ref::<PlaintextRefused>().is_some() {
            return Some(TlsReason::PlaintextRefused);
        }
        if let Some(r) = e.downcast_ref::<rustls::Error>() {
            return Some(from_rustls(r));
        }
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            if let Some(inner) = io.get_ref() {
                if let Some(found) = tls_reason(inner) {
                    return Some(found);
                }
            }
        }
        next = e.source();
    }
    None
}

fn from_rustls(e: &rustls::Error) -> TlsReason {
    use rustls::CertificateError as C;
    match e {
        rustls::Error::InvalidCertificate(c) => match c {
            C::UnknownIssuer | C::BadSignature => TlsReason::NotTrusted,
            C::NotValidForName | C::NotValidForNameContext { .. } => TlsReason::NameMismatch,
            C::Expired | C::ExpiredContext { .. } => TlsReason::Expired,
            C::NotValidYet | C::NotValidYetContext { .. } => TlsReason::NotYetValid,
            _ => TlsReason::HandshakeFailed,
        },
        _ => TlsReason::HandshakeFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn unset_means_required_with_built_in_roots() {
        let p = OutboundPolicy::from_lookup(lookup(&[])).unwrap();
        assert_eq!(p.tls(), OutboundTls::Required);
        assert_eq!(p.extra_root_count(), 0);
        assert!(p.bundle_path().is_none());
        let p = OutboundPolicy::from_lookup(lookup(&[(OUTBOUND_TLS_ENV, "")])).unwrap();
        assert_eq!(p.tls(), OutboundTls::Required);
    }

    #[test]
    fn optional_is_explicit_and_anything_else_is_refused() {
        let p = OutboundPolicy::from_lookup(lookup(&[(OUTBOUND_TLS_ENV, "optional")])).unwrap();
        assert!(p.allows_plaintext());
        for bad in ["disabled", "false", "Optional", "off"] {
            let err = OutboundPolicy::from_lookup(lookup(&[(OUTBOUND_TLS_ENV, bad)])).unwrap_err();
            assert!(err.contains(OUTBOUND_TLS_ENV), "{err}");
        }
    }

    #[test]
    fn a_bundle_that_is_missing_unreadable_or_empty_is_an_error() {
        let dir = std::env::temp_dir().join(format!("s22-bundle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("absent.pem");
        let err =
            OutboundPolicy::from_lookup(lookup(&[(CA_BUNDLE_ENV, missing.to_str().unwrap())]))
                .unwrap_err();
        assert!(
            err.contains(CA_BUNDLE_ENV) && err.contains("cannot be read"),
            "{err}"
        );

        // A directory is set but unreadable as a file.
        let err = OutboundPolicy::from_lookup(lookup(&[(CA_BUNDLE_ENV, dir.to_str().unwrap())]))
            .unwrap_err();
        assert!(err.contains(CA_BUNDLE_ENV), "{err}");

        let empty = dir.join("empty.pem");
        std::fs::write(&empty, b"").unwrap();
        let err = OutboundPolicy::from_lookup(lookup(&[(CA_BUNDLE_ENV, empty.to_str().unwrap())]))
            .unwrap_err();
        assert!(err.contains("no PEM certificates"), "{err}");

        let text = dir.join("text.pem");
        std::fs::write(&text, b"not a certificate\n").unwrap();
        let err = OutboundPolicy::from_lookup(lookup(&[(CA_BUNDLE_ENV, text.to_str().unwrap())]))
            .unwrap_err();
        assert!(err.contains(CA_BUNDLE_ENV), "{err}");

        let garbage = dir.join("garbage.pem");
        std::fs::write(
            &garbage,
            b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        assert!(
            OutboundPolicy::from_lookup(lookup(&[(CA_BUNDLE_ENV, garbage.to_str().unwrap())]))
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_scheme_rule_names_the_setting_and_the_opt_out() {
        let req = OutboundPolicy::required();
        assert!(req
            .check_target("X", "https://matrix.internal:8180")
            .is_ok());
        let err = req
            .check_target("MUNARIUM_MATRIX_BASE_URL", "http://matrix:8180")
            .unwrap_err();
        assert!(err.contains("MUNARIUM_MATRIX_BASE_URL"), "{err}");
        assert!(err.contains("MUNARIUM_OUTBOUND_TLS=optional"), "{err}");
        assert!(req.check_target("X", "ftp://h").is_err());
        assert!(req.check_target("X", "not a url").is_err());

        let opt = OutboundPolicy::plaintext_allowed();
        assert!(opt.check_target("X", "http://matrix:8180").is_ok());
        assert!(opt.check_target("X", "https://matrix:8180").is_ok());
        assert!(opt.check_target("X", "ftp://h").is_err());

        let refused = req.refuse_plaintext("endpoint", "http://h/v1").unwrap_err();
        assert_eq!(
            tls_reason(&refused as &(dyn StdError + 'static)),
            Some(TlsReason::PlaintextRefused)
        );
        assert!(opt.refuse_plaintext("endpoint", "http://h/v1").is_ok());
    }

    #[test]
    fn rustls_errors_map_to_the_fixed_reasons_through_an_io_error() {
        use rustls::CertificateError as C;
        for (cert_err, want) in [
            (C::UnknownIssuer, TlsReason::NotTrusted),
            (C::NotValidForName, TlsReason::NameMismatch),
            (C::Expired, TlsReason::Expired),
            (C::NotValidYet, TlsReason::NotYetValid),
            (C::BadEncoding, TlsReason::HandshakeFailed),
        ] {
            let io = std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                rustls::Error::InvalidCertificate(cert_err),
            );
            assert_eq!(tls_reason(&io), Some(want));
        }
        let io = std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            rustls::Error::InvalidMessage(rustls::InvalidMessage::InvalidContentType),
        );
        assert_eq!(tls_reason(&io), Some(TlsReason::HandshakeFailed));
        let plain = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        assert_eq!(tls_reason(&plain), None);
    }

    #[test]
    fn the_debug_form_never_carries_certificate_material() {
        let p = OutboundPolicy::required();
        let s = format!("{p:?}");
        assert!(s.contains("extra_roots: 0"), "{s}");
    }

    /// The spellings that replace or turn off certificate verification:
    /// reqwest's accept-invalid switches; rustls's dangerous configuration,
    /// the only way to install another verifier; implementing the server
    /// certificate verifier trait, which is how a custom verifier is written;
    /// and reqwest's preconfigured TLS hook, which takes a TLS configuration
    /// this module did not build. Importing the trait to call the standard
    /// WebPKI verifier (as `tls-init` does to check its own output) adds a
    /// check and is not matched. Assembled from parts so this file does not
    /// match itself.
    fn verification_bypasses(text: &str) -> Vec<String> {
        [
            ["danger_accept", "_invalid"].concat(),
            [".dangerous", "()"].concat(),
            ["ServerCertVerifier", " for "].concat(),
            ["use_preconfigured", "_tls"].concat(),
        ]
        .into_iter()
        .filter(|needle| text.contains(needle.as_str()))
        .collect()
    }

    #[test]
    fn the_verification_bypass_scan_finds_each_spelling() {
        // Each sample is split by `|`, removed before scanning, so this file
        // does not match its own samples.
        for (sample, expected) in [
            (
                "builder.danger|_accept_invalid_certs(true)",
                "danger|_accept_invalid",
            ),
            (
                "builder.danger|_accept_invalid_hostnames(true)",
                "danger|_accept_invalid",
            ),
            (
                "config.danger|ous().set_certificate_verifier(v)",
                ".danger|ous()",
            ),
            (
                "impl ServerCert|Verifier for AcceptAll {}",
                "ServerCert|Verifier for ",
            ),
            (
                "builder.use_pre|configured_tls(config)",
                "use_pre|configured_tls",
            ),
        ] {
            assert!(verification_bypasses(sample).is_empty(), "{sample}");
            let joined = sample.replace('|', "");
            assert_eq!(
                verification_bypasses(&joined),
                [expected.replace('|', "")],
                "{joined}"
            );
        }
        assert!(verification_bypasses("builder.add_root_certificate(c)").is_empty());
        // Calling the standard verifier through the imported trait is a check,
        // not a bypass.
        let check = "use rustls::client::danger::ServerCert|Verifier as _;
                     let v = WebPkiServerVerifier::builder(roots).build()?;
                     v.verify_server_cert(&leaf, &[], &name, &[], now)?;"
            .replace('|', "");
        assert!(verification_bypasses(&check).is_empty(), "{check}");
    }

    /// No code in the Server workspace, its conformance suite or its tests
    /// may turn certificate verification off or replace the verifier.
    #[test]
    fn no_source_in_the_workspace_disables_certificate_verification() {
        let server = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let roots: Vec<PathBuf> = ["src", "conformance", "tests"]
            .iter()
            .map(|d| server.join(d))
            .filter(|p| p.is_dir())
            .collect();
        assert!(
            roots.iter().any(|r| r.ends_with("conformance")),
            "{roots:?}"
        );
        let mut offenders = Vec::new();
        let mut stack = roots;
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n == "target") {
                        continue;
                    }
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    let found = verification_bypasses(&text);
                    if !found.is_empty() {
                        offenders.push((path, found));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "verification disabled in {offenders:?}"
        );
    }
}
