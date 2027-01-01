// SPDX-License-Identifier: Apache-2.0
//! `munarium-server tls-init`: generate a certificate set for Server, Matrix
//! and Lens (1.6.0, unit S-23).
//!
//! ```console
//! munarium-server tls-init --out <directory> [--name <service>]... [--client <name>]... [--san <name>]... [--days <n>] [--keep-existing]
//! ```
//!
//! Writes `ca.crt`, and `<service>.crt` and `<service>.key` for each service
//! (by default `server`, `matrix` and `lens`). Each leaf lists its service
//! name, `localhost`, `127.0.0.1` and `::1`, plus every `--san`, so one set
//! covers Compose service names and a browser or SDK on the host. `--client`
//! adds `<name>.crt` and `<name>.key` for a caller that identifies itself by
//! certificate, such as Server at the compute worker. That leaf is valid for
//! client authentication only and lists exactly its own name. Keys are
//! ECDSA P-256. The CA's private key exists only in memory and is never
//! written, so the set cannot be extended: generate a new one instead.
//!
//! The command refuses to overwrite any file, checks every target before it
//! writes the first one, prints each certificate's expiry, and reads no other
//! setting: it runs before the rest of the configuration is read. Each file
//! is written to a temporary name in `--out` and then linked into place,
//! which fails rather than replace a file; when any step fails, everything
//! this run wrote is removed, so a failed run leaves no partial set.
//! `--keep-existing` is for a one-shot Compose service that runs on every
//! `up`. It succeeds without writing only when the existing set is usable:
//! every file is present, each key matches its certificate and is not
//! readable by other users (Unix), and each certificate chains to `ca.crt`,
//! names its service and is within its validity period now. A partial,
//! mismatched, foreign or expired set is refused and left as it is.
//!
//! The set is for evaluation and for deployments without a corporate CA.
//! Corporate certificates replace it by changing files, not settings.

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
};
use std::path::{Path, PathBuf};
use tokio_rustls::rustls;

pub const SUBCOMMAND: &str = "tls-init";
const DEFAULT_SERVICES: [&str; 3] = ["server", "matrix", "lens"];
const DEFAULT_DAYS: u32 = 365;
const MAX_DAYS: u32 = 3_650;
const USAGE: &str = "usage: munarium-server tls-init --out <directory> \
                     [--name <service>]... [--client <name>]... [--san <name>]... [--days <n>] \
                     [--keep-existing]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub out: PathBuf,
    pub services: Vec<String>,
    /// Callers that authenticate with a client certificate.
    pub clients: Vec<String>,
    pub sans: Vec<String>,
    pub days: u32,
    /// Succeed without writing when the complete set is already present.
    pub keep_existing: bool,
}

/// One file of the set, before it is written.
struct Output {
    path: PathBuf,
    contents: String,
    private: bool,
}

/// What the command wrote, for the summary and for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub files: Vec<PathBuf>,
    /// `None` when `--keep-existing` found the complete set and wrote nothing.
    pub not_after: Option<chrono::NaiveDate>,
}

fn service_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name != "ca"
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut out = None;
    let mut services = Vec::new();
    let mut clients = Vec::new();
    let mut sans = Vec::new();
    let mut days = None;
    let mut keep_existing = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value. {USAGE}"))
        };
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            flag @ ("--name" | "--client") => {
                let name = value(flag)?;
                if !service_name_ok(&name) {
                    return Err(format!(
                        "{flag} {name:?}: a service name is lower-case letters, digits and \
                         hyphens (a DNS label), and not \"ca\""
                    ));
                }
                if services.contains(&name) || clients.contains(&name) {
                    return Err(format!("{flag} {name:?} is given twice"));
                }
                if flag == "--name" {
                    services.push(name);
                } else {
                    clients.push(name);
                }
            }
            "--san" => {
                let san = value("--san")?;
                if san.trim().is_empty() || san.contains(char::is_whitespace) {
                    return Err(format!("--san {san:?} is not a host name or address"));
                }
                sans.push(san);
            }
            "--days" => {
                let raw = value("--days")?;
                let n: u32 = raw
                    .parse()
                    .map_err(|_| format!("--days {raw:?} is not a whole number"))?;
                if n == 0 || n > MAX_DAYS {
                    return Err(format!("--days must be between 1 and {MAX_DAYS}, not {n}"));
                }
                days = Some(n);
            }
            "--keep-existing" => keep_existing = true,
            other => return Err(format!("unknown argument {other:?}. {USAGE}")),
        }
    }
    let out = out.ok_or_else(|| format!("--out is required. {USAGE}"))?;
    if services.is_empty() {
        services = DEFAULT_SERVICES.iter().map(|s| s.to_string()).collect();
        if let Some(name) = clients.iter().find(|name| services.contains(name)) {
            return Err(format!("--client {name:?} is also a service of this set"));
        }
    }
    Ok(Options {
        out,
        services,
        clients,
        sans,
        days: days.unwrap_or(DEFAULT_DAYS),
        keep_existing,
    })
}

/// A calendar date as rcgen's timestamp (midnight UTC).
macro_rules! ymd {
    ($date:expr) => {{
        use chrono::Datelike as _;
        let date: chrono::NaiveDate = $date;
        rcgen::date_time_ymd(date.year(), date.month() as u8, date.day() as u8)
    }};
}

fn leaves(options: &Options) -> impl Iterator<Item = (&String, ExtendedKeyUsagePurpose)> {
    let services = options
        .services
        .iter()
        .map(|name| (name, ExtendedKeyUsagePurpose::ServerAuth));
    let clients = options
        .clients
        .iter()
        .map(|name| (name, ExtendedKeyUsagePurpose::ClientAuth));
    services.chain(clients)
}

fn generate(
    options: &Options,
    today: chrono::NaiveDate,
) -> Result<(Vec<Output>, chrono::NaiveDate), String> {
    let err = |what: &str, e: rcgen::Error| format!("could not generate {what}: {e}");
    // A day of slack for clocks behind this one.
    let not_before = today - chrono::Days::new(1);
    let not_after = today + chrono::Days::new(u64::from(options.days));

    let ca_key =
        KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|e| err("the CA key", e))?;
    let mut ca = CertificateParams::new(Vec::<String>::new()).map_err(|e| err("the CA", e))?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Munarium generated CA");
    ca.distinguished_name = dn;
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    ca.not_before = ymd!(not_before);
    ca.not_after = ymd!(not_after);
    let ca_cert = ca.self_signed(&ca_key).map_err(|e| err("the CA", e))?;
    let issuer = Issuer::new(ca, ca_key);

    let mut outputs = vec![Output {
        path: options.out.join("ca.crt"),
        contents: ca_cert.pem(),
        private: false,
    }];
    for (service, usage) in leaves(options) {
        let mut names = vec![service.clone()];
        if usage == ExtendedKeyUsagePurpose::ServerAuth {
            names.extend(["localhost", "127.0.0.1", "::1"].map(String::from));
            for san in &options.sans {
                if !names.contains(san) {
                    names.push(san.clone());
                }
            }
        }
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| err(&format!("the {service} key"), e))?;
        let mut leaf = CertificateParams::new(names)
            .map_err(|e| err(&format!("the {service} certificate"), e))?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, service.as_str());
        leaf.distinguished_name = dn;
        leaf.is_ca = IsCa::ExplicitNoCa;
        leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf.extended_key_usages = vec![usage];
        leaf.use_authority_key_identifier_extension = true;
        leaf.not_before = ymd!(not_before);
        leaf.not_after = ymd!(not_after);
        let cert = leaf
            .signed_by(&key, &issuer)
            .map_err(|e| err(&format!("the {service} certificate"), e))?;
        outputs.push(Output {
            path: options.out.join(format!("{service}.crt")),
            contents: cert.pem(),
            private: false,
        });
        outputs.push(Output {
            path: options.out.join(format!("{service}.key")),
            contents: key.serialize_pem(),
            private: true,
        });
    }
    // The CA key is dropped here with `issuer`: it is never written.
    Ok((outputs, not_after))
}

/// Checks that an existing set is usable now: each service's key matches its
/// certificate (with the same loader and key-permission check the listener
/// uses), and each certificate chains to `ca.crt`, names its service and is
/// within its validity period at `now`.
fn verify_existing(options: &Options, now: rustls::pki_types::UnixTime) -> Result<(), String> {
    use rustls::client::danger::ServerCertVerifier as _;
    let unusable = |e: String| {
        format!(
            "the existing set in {} is not usable: {e}. Remove it (or choose an empty \
             --out directory) to generate a new set",
            options.out.display()
        )
    };
    let read_certs =
        |path: &Path| -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, String> {
            let pem = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let certs = rustls_pemfile::certs(&mut &pem[..])
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if certs.is_empty() {
                return Err(format!("{}: no certificate", path.display()));
            }
            Ok(certs)
        };
    let ca_path = options.out.join("ca.crt");
    let mut roots = rustls::RootCertStore::empty();
    for cert in read_certs(&ca_path).map_err(unusable)? {
        roots
            .add(cert)
            .map_err(|e| unusable(format!("{}: {e}", ca_path.display())))?;
    }
    let roots = std::sync::Arc::new(roots);
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
        roots.clone(),
        provider.clone(),
    )
    .build()
    .map_err(|e| unusable(format!("{}: {e}", ca_path.display())))?;
    let callers = rustls::server::WebPkiClientVerifier::builder_with_provider(roots, provider)
        .build()
        .map_err(|e| unusable(format!("{}: {e}", ca_path.display())))?;
    for (service, usage) in leaves(options) {
        let cert = options.out.join(format!("{service}.crt"));
        let key = options.out.join(format!("{service}.key"));
        crate::listener_tls::LoadedTls::load(&cert, &key).map_err(unusable)?;
        let chain = read_certs(&cert).map_err(unusable)?;
        let name = rustls::pki_types::ServerName::try_from(service.clone())
            .map_err(|e| unusable(format!("{service}: {e}")))?;
        let verified = if usage == ExtendedKeyUsagePurpose::ClientAuth {
            callers
                .verify_client_cert(&chain[0], &chain[1..], now)
                .and_then(|_| {
                    let leaf = rustls::server::ParsedCertificate::try_from(&chain[0])?;
                    rustls::client::verify_server_name(&leaf, &name)
                })
        } else {
            verifier
                .verify_server_cert(&chain[0], &chain[1..], &name, &[], now)
                .map(|_| ())
        };
        verified.map_err(|e| {
            unusable(format!(
                "{} does not verify against {} for {service}: {e}",
                cert.display(),
                ca_path.display()
            ))
        })?;
    }
    Ok(())
}

/// A temporary name beside `path`, unique to this process.
fn temporary(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.tls-init-{}.tmp", std::process::id()))
}

/// Writes every output, or nothing: each file goes to a temporary name and
/// is then hard-linked to its final name, which fails if that name exists,
/// so no file is ever replaced. On any failure, the files already linked by
/// this run and every temporary file are removed.
fn write_all(outputs: &[Output]) -> Result<Vec<PathBuf>, String> {
    let mut temps: Vec<PathBuf> = Vec::new();
    let mut linked: Vec<PathBuf> = Vec::new();
    let result = (|| {
        for output in outputs {
            let temp = temporary(&output.path);
            write_new(&temp, &output.contents, output.private)
                .map_err(|e| format!("{}: {e}", temp.display()))?;
            temps.push(temp);
        }
        for (output, temp) in outputs.iter().zip(&temps) {
            std::fs::hard_link(temp, &output.path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    format!(
                        "{} already exists; tls-init never overwrites a file",
                        output.path.display()
                    )
                } else {
                    format!("{}: {e}", output.path.display())
                }
            })?;
            linked.push(output.path.clone());
        }
        Ok(())
    })();
    for temp in &temps {
        let _ = std::fs::remove_file(temp);
    }
    match result {
        Ok(()) => Ok(linked),
        Err(e) => {
            for path in &linked {
                let _ = std::fs::remove_file(path);
            }
            Err(e)
        }
    }
}

fn write_new(path: &Path, contents: &str, private: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(if private { 0o600 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

/// Generates the set into `options.out`. Refuses before writing anything if
/// any target file already exists; under `--keep-existing`, succeeds without
/// writing when the complete set is present and usable at `now`.
pub fn run_with(
    options: &Options,
    today: chrono::NaiveDate,
    now: rustls::pki_types::UnixTime,
) -> Result<Written, String> {
    let (outputs, not_after) = generate(options, today)?;
    if options.keep_existing && outputs.iter().all(|o| o.path.exists()) {
        verify_existing(options, now)?;
        return Ok(Written {
            files: Vec::new(),
            not_after: None,
        });
    }
    if let Some(existing) = outputs.iter().find(|o| o.path.exists()) {
        return Err(format!(
            "{} already exists; tls-init never overwrites a file. Choose an empty --out directory",
            existing.path.display()
        ));
    }
    std::fs::create_dir_all(&options.out)
        .map_err(|e| format!("--out {}: {e}", options.out.display()))?;
    let files = write_all(&outputs)?;
    Ok(Written {
        files,
        not_after: Some(not_after),
    })
}

/// The subcommand's entry point: returns the process exit status.
pub fn run(args: &[String]) -> i32 {
    let options = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("tls-init: {e}");
            return 2;
        }
    };
    match run_with(
        &options,
        chrono::Utc::now().date_naive(),
        rustls::pki_types::UnixTime::now(),
    ) {
        Ok(Written {
            not_after: None, ..
        }) => {
            println!(
                "the set in {} is already complete; nothing written (--keep-existing)",
                options.out.display()
            );
            0
        }
        Ok(Written {
            files,
            not_after: Some(not_after),
        }) => {
            for file in &files {
                println!("wrote {}", file.display());
            }
            println!(
                "every certificate expires on {} (UTC). Record the date: \
                 replace the set and restart each service before then.",
                not_after
            );
            println!(
                "ca.crt is the trust anchor for MUNARIUM_CA_BUNDLE_FILE, \
                 MUNARIUM_MATRIX_CA_BUNDLE_FILE and MUNARIUMCTL_CA_BUNDLE_FILE. \
                 The CA key was not written; generate a new set to add a service."
            );
            0
        }
        Err(e) => {
            eprintln!("tls-init: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments_are_validated() {
        let o = parse(&args(&["--out", "d"])).unwrap();
        assert_eq!(o.services, vec!["server", "matrix", "lens"]);
        assert_eq!(o.days, DEFAULT_DAYS);
        let o = parse(&args(&[
            "--out",
            "d",
            "--name",
            "munarium-server",
            "--san",
            "console.example",
            "--days",
            "30",
        ]))
        .unwrap();
        assert_eq!(o.services, vec!["munarium-server"]);
        assert_eq!(o.sans, vec!["console.example"]);
        assert_eq!(o.days, 30);
        assert!(!o.keep_existing);
        assert!(
            parse(&args(&["--out", "d", "--keep-existing"]))
                .unwrap()
                .keep_existing
        );
        for bad in [
            &[][..],
            &["--name", "server"][..],
            &["--out"][..],
            &["--out", "d", "--name", "Server"][..],
            &["--out", "d", "--name", "ca"][..],
            &["--out", "d", "--name", "a", "--name", "a"][..],
            &["--out", "d", "--name", "a", "--client", "a"][..],
            &["--out", "d", "--client", "server"][..],
            &["--out", "d", "--client", "*"][..],
            &["--out", "d", "--days", "0"][..],
            &["--out", "d", "--days", "3651"][..],
            &["--out", "d", "--days", "x"][..],
            &["--out", "d", "--san", "a b"][..],
            &["--out", "d", "--force"][..],
            &["--out", "d", "--keep-existing=yes"][..],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    fn date(y: i32, m: u32, d: u32) -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    /// Noon UTC on `day`, as the verifier's clock.
    fn noon(day: chrono::NaiveDate) -> rustls::pki_types::UnixTime {
        let secs = day.and_hms_opt(12, 0, 0).unwrap().and_utc().timestamp();
        rustls::pki_types::UnixTime::since_unix_epoch(std::time::Duration::from_secs(
            u64::try_from(secs).unwrap(),
        ))
    }

    fn keep(out: &Path, extra: &[&str]) -> Options {
        let mut list = vec!["--out", out.to_str().unwrap(), "--name", "server"];
        list.extend_from_slice(extra);
        Options {
            keep_existing: true,
            ..parse(&args(&list)).unwrap()
        }
    }

    fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn keep_existing_accepts_only_a_complete_usable_set() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("set");
        let today = date(2026, 12, 7);
        let options = keep(&out, &[]);
        let first = run_with(&options, today, noon(today)).unwrap();
        assert_eq!(first.files.len(), 3, "ca.crt, server.crt, server.key");
        assert_eq!(first.not_after, Some(date(2027, 12, 7)));
        let before = snapshot(&out);
        assert_eq!(before.len(), 3, "no temporary file is left behind");
        // Complete and usable: nothing written, nothing changed.
        let again = run_with(&options, today, noon(date(2027, 6, 1))).unwrap();
        assert!(again.files.is_empty() && again.not_after.is_none());
        assert_eq!(snapshot(&out), before);
        // Without the flag the same directory is refused.
        let strict = Options {
            keep_existing: false,
            ..options.clone()
        };
        assert!(run_with(&strict, today, noon(today))
            .unwrap_err()
            .contains("already exists"));
        // Expired: refused, and left as it is.
        let err = run_with(&options, today, noon(date(2028, 1, 1))).unwrap_err();
        assert!(err.contains("is not usable"), "{err}");
        assert_eq!(snapshot(&out), before);
        // Partial: refused even with the flag, and nothing is added.
        std::fs::remove_file(out.join("server.key")).unwrap();
        assert!(run_with(&options, today, noon(today))
            .unwrap_err()
            .contains("already exists"));
        assert!(!out.join("server.key").exists());
    }

    /// The compute worker accepts Server by this certificate. It must not
    /// serve, and no other certificate of the set may act as a caller.
    #[test]
    fn a_client_leaf_authenticates_its_one_name_and_nothing_else() {
        use rustls::{client::danger::ServerCertVerifier as _, pki_types::ServerName};
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("set");
        let today = date(2026, 12, 7);
        let options = keep(&out, &["--client", "caller", "--san", "other"]);
        assert_eq!(
            run_with(&options, today, noon(today)).unwrap().files.len(),
            5
        );
        assert!(run_with(&options, today, noon(today))
            .unwrap()
            .files
            .is_empty());
        let read = |name: &str| {
            let pem = std::fs::read(out.join(name)).unwrap();
            let der = rustls_pemfile::certs(&mut &pem[..])
                .next()
                .unwrap()
                .unwrap();
            der
        };
        let mut roots = rustls::RootCertStore::empty();
        roots.add(read("ca.crt")).unwrap();
        let roots = std::sync::Arc::new(roots);
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let callers = rustls::server::WebPkiClientVerifier::builder_with_provider(
            roots.clone(),
            provider.clone(),
        )
        .build()
        .unwrap();
        let servers = rustls::client::WebPkiServerVerifier::builder_with_provider(roots, provider)
            .build()
            .unwrap();
        let (caller, server) = (read("caller.crt"), read("server.crt"));
        assert!(callers
            .verify_client_cert(&caller, &[], noon(today))
            .is_ok());
        assert!(callers
            .verify_client_cert(&server, &[], noon(today))
            .is_err());
        let name = |n: &'static str| ServerName::try_from(n).unwrap();
        assert!(servers
            .verify_server_cert(&server, &[], &name("server"), &[], noon(today))
            .is_ok());
        assert!(servers
            .verify_server_cert(&caller, &[], &name("caller"), &[], noon(today))
            .is_err());
        let leaf = rustls::server::ParsedCertificate::try_from(&caller).unwrap();
        assert!(rustls::client::verify_server_name(&leaf, &name("caller")).is_ok());
        for other in ["server", "localhost", "other"] {
            assert!(rustls::client::verify_server_name(&leaf, &name(other)).is_err());
        }
        // A service certificate under the caller's name is not a usable set.
        for ext in ["crt", "key"] {
            let to = out.join(format!("caller.{ext}"));
            std::fs::remove_file(&to).unwrap();
            std::fs::copy(out.join(format!("server.{ext}")), to).unwrap();
        }
        let err = run_with(&options, today, noon(today)).unwrap_err();
        assert!(err.contains("does not verify against"), "{err}");
    }

    #[test]
    fn keep_existing_refuses_a_foreign_or_mismatched_set() {
        let dir = tempfile::tempdir().unwrap();
        let today = date(2026, 12, 7);
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        run_with(&keep(&a, &[]), today, noon(today)).unwrap();
        run_with(&keep(&b, &[]), today, noon(today)).unwrap();
        // A CA from another set: the leaf does not chain to it.
        let mixed = dir.path().join("mixed");
        std::fs::create_dir(&mixed).unwrap();
        std::fs::copy(b.join("ca.crt"), mixed.join("ca.crt")).unwrap();
        for f in ["server.crt", "server.key"] {
            std::fs::copy(a.join(f), mixed.join(f)).unwrap();
        }
        let err = run_with(&keep(&mixed, &[]), today, noon(today)).unwrap_err();
        assert!(err.contains("does not verify against"), "{err}");
        // A key from another set: it does not match the certificate.
        let swapped = dir.path().join("swapped");
        std::fs::create_dir(&swapped).unwrap();
        for f in ["ca.crt", "server.crt"] {
            std::fs::copy(a.join(f), swapped.join(f)).unwrap();
        }
        std::fs::copy(b.join("server.key"), swapped.join("server.key")).unwrap();
        let err = run_with(&keep(&swapped, &[]), today, noon(today)).unwrap_err();
        assert!(err.contains("does not match the certificate"), "{err}");
    }

    #[test]
    fn a_failed_write_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("set");
        std::fs::create_dir(&out).unwrap();
        let today = date(2026, 12, 7);
        let (outputs, _) = generate(&keep(&out, &[]), today).unwrap();
        // A file appears at the last target after the up-front check: the
        // link fails, and the files this run already placed are removed.
        let last = outputs.last().unwrap().path.clone();
        std::fs::write(&last, "someone else's").unwrap();
        let err = write_all(&outputs).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        let left = snapshot(&out);
        assert_eq!(
            left,
            vec![(
                last.file_name().unwrap().to_string_lossy().into_owned(),
                b"someone else's".to_vec()
            )],
            "only the pre-existing file remains, unchanged"
        );
    }
}
