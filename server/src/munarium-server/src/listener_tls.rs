// SPDX-License-Identifier: Apache-2.0
//! TLS on Server's own listeners (1.6.0, unit S-23).
//!
//! HTTPS is the default for the REST listener (the API, `/mcp`, `/docs` and
//! the console) and for the direct gRPC listener. The settings:
//!
//! - `MUNARIUM_TLS`: `enabled` (the default) or `disabled`. `disabled` is the
//!   only way to get a plaintext listener; any other value is an error.
//! - `MUNARIUM_TLS_CERT_FILE` and `MUNARIUM_TLS_KEY_FILE`: PEM. The certificate
//!   file holds the leaf first and then any intermediates; the key file holds
//!   one private key. Both are required while TLS is enabled, and either one
//!   given together with `disabled` is an error, so a half-finished change
//!   cannot pass as an encrypted one.
//! - `MUNARIUM_CONSOLE_PUBLIC_URL`: the origin at which browsers reach the
//!   console. With an `https://` origin on a plaintext listener (TLS
//!   terminated at a load balancer), the console still issues `Secure`
//!   cookies. An `http://` origin with a TLS listener is a contradiction and
//!   an error.
//!
//! The platform profile keeps its own mutual-TLS listeners and files
//! (`platform_tls.rs`): with it, the two file settings are not read and
//! `MUNARIUM_TLS=disabled` is an error. The ops listener stays plaintext.
//!
//! No decision here reads a request header: the posture comes from
//! configuration only. The design is in
//! `server/docs/design/unified-console-1.6.0/integration.md`, "Listeners" and
//! "The console over HTTPS and over plain HTTP".

use crate::rest_socket::RestSocket;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_rustls::{rustls, server::TlsStream, TlsAcceptor};

pub const TLS: &str = "MUNARIUM_TLS";
pub const CERT_FILE: &str = "MUNARIUM_TLS_CERT_FILE";
pub const KEY_FILE: &str = "MUNARIUM_TLS_KEY_FILE";
pub const PUBLIC_URL: &str = "MUNARIUM_CONSOLE_PUBLIC_URL";
const PROFILE: &str = "MUNARIUM_AUTHORITY_PROFILE";

/// The same bounds as the platform listener (`platform_tls.rs`): a client
/// that opens a connection and never finishes the handshake is dropped after
/// this long, and at most this many handshakes are pending at once.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PENDING_HANDSHAKES: usize = 64;

/// How Server's REST and direct gRPC listeners are served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenerTls {
    /// TLS from these two PEM files. The default.
    Enabled {
        cert_file: PathBuf,
        key_file: PathBuf,
    },
    /// Plain HTTP, by the explicit `MUNARIUM_TLS=disabled`.
    Disabled,
    /// The platform profile's mutual TLS, from its own configuration file.
    Platform,
}

impl ListenerTls {
    /// Whether the listener serves TLS.
    pub fn serves_tls(&self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

/// `MUNARIUM_CONSOLE_PUBLIC_URL`, validated: a scheme, a host and an
/// optional port, nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicUrl {
    /// The origin as configured, without a trailing slash.
    pub origin: String,
    pub https: bool,
}

impl PublicUrl {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let bad = |why: &str| {
            format!(
                "{PUBLIC_URL} must be an origin such as https://console.example \
                 (a scheme, a host and an optional port, nothing else): {why}"
            )
        };
        let url = reqwest::Url::parse(raw).map_err(|e| bad(&e.to_string()))?;
        let https = match url.scheme() {
            "https" => true,
            "http" => false,
            other => return Err(bad(&format!("the scheme is {other:?}"))),
        };
        if url.host_str().is_none_or(str::is_empty) {
            return Err(bad("it has no host"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(bad("it carries credentials"));
        }
        if url.path() != "/" {
            return Err(bad("it has a path"));
        }
        if url.query().is_some() {
            return Err(bad("it has a query"));
        }
        if url.fragment().is_some() {
            return Err(bad("it has a fragment"));
        }
        // Url::origin serialises scheme://host[:port], dropping a default port.
        Ok(Self {
            origin: url.origin().ascii_serialization(),
            https,
        })
    }
}

/// The validated listener settings. Reading them reads no file; [`load`]
/// opens and checks the certificate and key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transport {
    pub listener: ListenerTls,
    pub public_url: Option<PublicUrl>,
}

fn trimmed(var: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    var(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// `MUNARIUM_TLS` alone: `Ok(true)` for TLS, `Ok(false)` for `disabled`.
fn tls_value(var: &impl Fn(&str) -> Option<String>) -> Result<bool, String> {
    match trimmed(var, TLS).as_deref() {
        None | Some("enabled") => Ok(true),
        Some("disabled") => Ok(false),
        Some(other) => Err(format!(
            "{TLS} must be enabled or disabled, not {other:?}. TLS is the default; \
             disabled is the explicit opt-out that serves plain HTTP"
        )),
    }
}

fn platform_profile(var: &impl Fn(&str) -> Option<String>) -> bool {
    trimmed(var, PROFILE).as_deref() == Some("platform-v1")
}

fn public_url(
    var: &impl Fn(&str) -> Option<String>,
    serves_tls: bool,
) -> Result<Option<PublicUrl>, String> {
    let Some(raw) = trimmed(var, PUBLIC_URL) else {
        return Ok(None);
    };
    let url = PublicUrl::parse(&raw)?;
    if serves_tls && !url.https {
        return Err(format!(
            "{PUBLIC_URL} is an http:// origin but the listener serves TLS: \
             browsers would be sent to plain HTTP. Use the https:// origin"
        ));
    }
    Ok(Some(url))
}

impl Transport {
    /// Reads and validates the settings through `var` (the process
    /// environment in production).
    pub fn from_lookup(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let tls = tls_value(&var)?;
        let cert = trimmed(&var, CERT_FILE);
        let key = trimmed(&var, KEY_FILE);
        let listener = if platform_profile(&var) {
            if !tls {
                return Err(format!(
                    "{TLS}=disabled cannot be combined with {PROFILE}=platform-v1: \
                     the platform profile always serves mutual TLS from its own files"
                ));
            }
            ListenerTls::Platform
        } else if !tls {
            if let Some(name) = [(CERT_FILE, &cert), (KEY_FILE, &key)]
                .iter()
                .find_map(|(name, value)| value.as_ref().map(|_| *name))
            {
                return Err(format!(
                    "{name} is set but {TLS}=disabled: remove {name} to serve plain HTTP, \
                     or remove {TLS}=disabled to serve TLS"
                ));
            }
            ListenerTls::Disabled
        } else {
            let missing = |name: &str| {
                format!(
                    "{name} is not set. TLS is the default for the REST and gRPC listeners: \
                     set {CERT_FILE} and {KEY_FILE} to PEM files (`munarium-server tls-init` \
                     generates a set), or set {TLS}=disabled to serve plain HTTP"
                )
            };
            ListenerTls::Enabled {
                cert_file: cert.ok_or_else(|| missing(CERT_FILE))?.into(),
                key_file: key.ok_or_else(|| missing(KEY_FILE))?.into(),
            }
        };
        let public_url = public_url(&var, listener.serves_tls())?;
        Ok(Self {
            listener,
            public_url,
        })
    }

    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Opens the certificate and key, checks that they are PEM and that the
    /// key matches the certificate, and returns what the listeners serve.
    /// `None` when Server's own TLS is not in use.
    pub fn load(&self) -> Result<Option<LoadedTls>, String> {
        match &self.listener {
            ListenerTls::Enabled {
                cert_file,
                key_file,
            } => LoadedTls::load(cert_file, key_file).map(Some),
            ListenerTls::Disabled | ListenerTls::Platform => Ok(None),
        }
    }
}

/// Whether the console's browser path is secure, read through `var` without
/// opening any file. The console-session settings use it to force the
/// `Secure` cookie; a missing certificate is reported by [`Transport`].
pub fn browser_path_secure(var: impl Fn(&str) -> Option<String>) -> Result<bool, String> {
    let serves_tls = platform_profile(&var) || tls_value(&var)?;
    let url = public_url(&var, serves_tls)?;
    Ok(serves_tls || url.is_some_and(|u| u.https))
}

/// A checked certificate and key, ready for both listeners.
#[derive(Clone)]
pub struct LoadedTls {
    rest: Arc<rustls::ServerConfig>,
    cert_pem: Vec<u8>,
    key_pem: Vec<u8>,
}

impl std::fmt::Debug for LoadedTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the key, and not the certificate either: logs carry neither.
        f.write_str("LoadedTls { .. }")
    }
}

fn read(name: &str, path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{name} {}: cannot read the file: {e}", path.display()))
}

/// Refuses a private key that other users can read (Unix). The rule is
/// PostgreSQL's for its server key: a key owned by any user other than root
/// must allow nothing beyond its owner (`0600` or stricter); a key owned by
/// root may also be readable by its group (`0640` or stricter), which is how
/// a Kubernetes Secret volume shares a root-owned key with the pod's
/// `fsGroup`. Nothing may grant access to other users, or write or execute
/// access to the group. Windows has no mode bits to check: protect the key
/// with the directory's access control list instead.
#[cfg(unix)]
pub fn key_permissions_ok(key_file: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(key_file)
        .map_err(|e| format!("{KEY_FILE} {}: {e}", key_file.display()))?;
    key_mode_ok(meta.uid(), meta.mode()).map_err(|allowed| {
        format!(
            "{KEY_FILE} {} has mode {:04o}, which lets other users read the private key;              allow at most {allowed:04o} (chmod {allowed:o})",
            key_file.display(),
            meta.mode() & 0o7777
        )
    })
}

#[cfg(not(unix))]
pub fn key_permissions_ok(_key_file: &Path) -> Result<(), String> {
    Ok(())
}

/// `Ok` when `mode` is acceptable for a key owned by `uid`; otherwise the
/// most permissive mode that would be.
#[cfg_attr(not(unix), allow(dead_code))]
fn key_mode_ok(uid: u32, mode: u32) -> Result<(), u32> {
    let (forbidden, allowed) = if uid == 0 {
        (0o037, 0o640)
    } else {
        (0o077, 0o600)
    };
    if mode & forbidden == 0 {
        Ok(())
    } else {
        Err(allowed)
    }
}

impl LoadedTls {
    pub fn load(cert_file: &Path, key_file: &Path) -> Result<Self, String> {
        let cert_pem = read(CERT_FILE, cert_file)?;
        let key_pem = read(KEY_FILE, key_file)?;
        key_permissions_ok(key_file)?;
        let not_pem = |name: &str, path: &Path, what: &str| {
            format!("{name} {}: not a PEM file holding {what}", path.display())
        };
        let chain = rustls_pemfile::certs(&mut &cert_pem[..])
            .collect::<io::Result<Vec<_>>>()
            .map_err(|_| not_pem(CERT_FILE, cert_file, "a certificate chain"))?;
        if chain.is_empty() {
            return Err(not_pem(CERT_FILE, cert_file, "a certificate chain"));
        }
        let key = rustls_pemfile::private_key(&mut &key_pem[..])
            .ok()
            .flatten()
            .ok_or_else(|| not_pem(KEY_FILE, key_file, "a private key"))?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut rest = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS protocol versions: {e}"))?
            .with_no_client_auth()
            // Checks that the key parses and matches the leaf certificate.
            .with_single_cert(chain, key)
            .map_err(|e| {
                format!(
                    "{KEY_FILE} {} does not match the certificate in {CERT_FILE} {}: {e}",
                    key_file.display(),
                    cert_file.display()
                )
            })?;
        rest.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Self {
            rest: Arc::new(rest),
            cert_pem,
            key_pem,
        })
    }

    /// The direct gRPC listener's TLS: the same identity, no client root
    /// (unlike the platform profile's `grpc_tls`).
    pub fn grpc(&self) -> tonic::transport::ServerTlsConfig {
        tonic::transport::ServerTlsConfig::new().identity(tonic::transport::Identity::from_pem(
            &self.cert_pem,
            &self.key_pem,
        ))
    }

    pub fn listener(&self, listener: TcpListener) -> TlsListener {
        TlsListener {
            listener,
            tls: TlsAcceptor::from(self.rest.clone()),
            pending: tokio::task::JoinSet::new(),
        }
    }
}

/// A server-authenticated TLS listener for axum, built the way the platform
/// profile's `MtlsListener` is, without the client verifier. A connection
/// that does not complete a TLS handshake within the timeout, including a
/// plain HTTP request, is closed without an HTTP response.
pub struct TlsListener {
    listener: TcpListener,
    tls: TlsAcceptor,
    pending: tokio::task::JoinSet<Option<(TlsStream<RestSocket>, std::net::SocketAddr)>>,
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<RestSocket>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                connection = self.listener.accept(), if self.pending.len() < MAX_PENDING_HANDSHAKES => {
                    if let Ok((stream, addr)) = connection {
                        let tls = self.tls.clone();
                        self.pending.spawn(async move {
                            let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, tls.accept(RestSocket::new(stream)))
                                .await
                                .ok()?
                                .ok()?;
                            Some((stream, addr))
                        });
                    } else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                result = self.pending.join_next(), if !self.pending.is_empty() => {
                    if let Some(Ok(Some(connection))) = result {
                        return connection;
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_key_others_can_read_is_refused() {
        // Owned by the service user: owner only.
        assert!(super::key_mode_ok(65532, 0o100600).is_ok());
        assert!(super::key_mode_ok(65532, 0o100400).is_ok());
        for mode in [0o640, 0o440, 0o604, 0o644, 0o660, 0o666] {
            assert_eq!(super::key_mode_ok(65532, mode), Err(0o600), "{mode:o}");
        }
        // Owned by root (a Kubernetes Secret with fsGroup): group read too.
        assert!(super::key_mode_ok(0, 0o440).is_ok());
        assert!(super::key_mode_ok(0, 0o640).is_ok());
        for mode in [0o644, 0o660, 0o604, 0o650] {
            assert_eq!(super::key_mode_ok(0, mode), Err(0o640), "{mode:o}");
        }
    }

    use super::*;

    impl Transport {
        fn browser_path_secure(&self) -> bool {
            self.listener.serves_tls() || self.public_url.as_ref().is_some_and(|u| u.https)
        }
    }

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn tls_is_the_default_and_needs_both_files() {
        let err = Transport::from_lookup(lookup(&[])).unwrap_err();
        assert!(
            err.contains(CERT_FILE) && err.contains("MUNARIUM_TLS=disabled"),
            "{err}"
        );
        let err = Transport::from_lookup(lookup(&[(CERT_FILE, "c.pem")])).unwrap_err();
        assert!(err.starts_with(KEY_FILE), "{err}");
        let err = Transport::from_lookup(lookup(&[(KEY_FILE, "k.pem")])).unwrap_err();
        assert!(err.starts_with(CERT_FILE), "{err}");
        let t = Transport::from_lookup(lookup(&[
            (TLS, "enabled"),
            (CERT_FILE, "c.pem"),
            (KEY_FILE, "k.pem"),
        ]))
        .unwrap();
        assert_eq!(
            t.listener,
            ListenerTls::Enabled {
                cert_file: "c.pem".into(),
                key_file: "k.pem".into()
            }
        );
        assert!(t.browser_path_secure());
    }

    #[test]
    fn disabled_is_the_only_plaintext_value_and_takes_no_certificate() {
        let t = Transport::from_lookup(lookup(&[(TLS, "disabled")])).unwrap();
        assert_eq!(t.listener, ListenerTls::Disabled);
        assert!(!t.browser_path_secure());
        assert!(t.load().unwrap().is_none());
        for value in ["off", "false", "Disabled", "plaintext", "0"] {
            let err = Transport::from_lookup(lookup(&[(TLS, value)])).unwrap_err();
            assert!(
                err.starts_with("MUNARIUM_TLS must be enabled or disabled"),
                "{err}"
            );
        }
        for name in [CERT_FILE, KEY_FILE] {
            let err =
                Transport::from_lookup(lookup(&[(TLS, "disabled"), (name, "x.pem")])).unwrap_err();
            assert!(
                err.starts_with(name) && err.contains("MUNARIUM_TLS=disabled"),
                "{err}"
            );
        }
    }

    #[test]
    fn the_platform_profile_keeps_its_own_listeners() {
        let t = Transport::from_lookup(lookup(&[
            (PROFILE, "platform-v1"),
            (CERT_FILE, "ignored.pem"),
        ]))
        .unwrap();
        assert_eq!(t.listener, ListenerTls::Platform);
        assert!(t.browser_path_secure());
        assert!(t.load().unwrap().is_none(), "the two files are not read");
        let err = Transport::from_lookup(lookup(&[(PROFILE, "platform-v1"), (TLS, "disabled")]))
            .unwrap_err();
        assert!(err.contains("platform-v1"), "{err}");
    }

    #[test]
    fn the_public_url_is_an_origin_and_agrees_with_the_listener() {
        let plain = |url: &'static str| {
            Transport::from_lookup(lookup(&[(TLS, "disabled"), (PUBLIC_URL, url)]))
        };
        let t = plain("https://console.example").unwrap();
        assert_eq!(
            t.public_url,
            Some(PublicUrl {
                origin: "https://console.example".into(),
                https: true
            })
        );
        assert!(t.browser_path_secure(), "TLS terminated upstream");
        let t = plain("https://console.example:8443/").unwrap();
        assert_eq!(t.public_url.unwrap().origin, "https://console.example:8443");
        let t = plain("http://console.internal").unwrap();
        assert!(!t.browser_path_secure());
        for bad in [
            "https://console.example/admin",
            "https://console.example/?q=1",
            "https://console.example/#top",
            "https://user:pass@console.example",
            "https://user@console.example",
            "ftp://console.example",
            "console.example",
            "https://",
        ] {
            assert!(plain(bad).is_err(), "{bad}");
        }
        let err = Transport::from_lookup(lookup(&[
            (CERT_FILE, "c.pem"),
            (KEY_FILE, "k.pem"),
            (PUBLIC_URL, "http://console.example"),
        ]))
        .unwrap_err();
        assert!(
            err.starts_with(PUBLIC_URL) && err.contains("serves TLS"),
            "{err}"
        );
    }

    #[test]
    fn the_cookie_posture_reads_no_file_and_no_header() {
        assert!(browser_path_secure(lookup(&[])).unwrap(), "TLS by default");
        assert!(!browser_path_secure(lookup(&[(TLS, "disabled")])).unwrap());
        assert!(browser_path_secure(lookup(&[
            (TLS, "disabled"),
            (PUBLIC_URL, "https://console.example")
        ]))
        .unwrap());
        assert!(!browser_path_secure(lookup(&[
            (TLS, "disabled"),
            (PUBLIC_URL, "http://console.example")
        ]))
        .unwrap());
        assert!(browser_path_secure(lookup(&[(PROFILE, "platform-v1")])).unwrap());
        assert!(browser_path_secure(lookup(&[(TLS, "maybe")])).is_err());
        // Header-like names mean nothing here.
        assert!(!browser_path_secure(lookup(&[
            (TLS, "disabled"),
            ("X-Forwarded-Proto", "https"),
            ("HTTP_X_FORWARDED_PROTO", "https"),
        ]))
        .unwrap());
    }
}
