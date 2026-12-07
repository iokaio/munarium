// SPDX-License-Identifier: Apache-2.0
//! `munarium-server tls-init`: generate a certificate set for Server, Matrix
//! and Lens (1.6.0, unit S-23).
//!
//! ```console
//! munarium-server tls-init --out <directory> [--name <service>]... [--san <name>]... [--days <n>] [--keep-existing]
//! ```
//!
//! Writes `ca.crt`, and `<service>.crt` and `<service>.key` for each service
//! (by default `server`, `matrix` and `lens`). Each leaf lists its service
//! name, `localhost`, `127.0.0.1` and `::1`, plus every `--san`, so one set
//! covers Compose service names and a browser or SDK on the host. Keys are
//! ECDSA P-256. The CA's private key exists only in memory and is never
//! written, so the set cannot be extended: generate a new one instead.
//!
//! The command refuses to overwrite any file, checks every target before it
//! writes the first one, prints each certificate's expiry, and reads no other
//! setting: it runs before the rest of the configuration is read.
//! `--keep-existing` is for a one-shot Compose service that runs on every
//! `up`: when every file of the set is already present it writes nothing and
//! succeeds, and when only some are present it still refuses.
//!
//! The set is for evaluation and for deployments without a corporate CA.
//! Corporate certificates replace it by changing files, not settings.

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
};
use std::path::{Path, PathBuf};

pub const SUBCOMMAND: &str = "tls-init";
const DEFAULT_SERVICES: [&str; 3] = ["server", "matrix", "lens"];
const DEFAULT_DAYS: u32 = 365;
const MAX_DAYS: u32 = 3_650;
const USAGE: &str = "usage: munarium-server tls-init --out <directory> \
                     [--name <service>]... [--san <name>]... [--days <n>] [--keep-existing]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub out: PathBuf,
    pub services: Vec<String>,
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
            "--name" => {
                let name = value("--name")?;
                if !service_name_ok(&name) {
                    return Err(format!(
                        "--name {name:?}: a service name is lower-case letters, digits and \
                         hyphens (a DNS label), and not \"ca\""
                    ));
                }
                if services.contains(&name) {
                    return Err(format!("--name {name:?} is given twice"));
                }
                services.push(name);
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
    }
    Ok(Options {
        out,
        services,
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
    for service in &options.services {
        let mut names = vec![
            service.clone(),
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ];
        for san in &options.sans {
            if !names.contains(san) {
                names.push(san.clone());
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
        leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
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
/// any target file already exists.
pub fn run_with(options: &Options, today: chrono::NaiveDate) -> Result<Written, String> {
    let (outputs, not_after) = generate(options, today)?;
    if options.keep_existing && outputs.iter().all(|o| o.path.exists()) {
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
    let mut files = Vec::new();
    for output in &outputs {
        write_new(&output.path, &output.contents, output.private)
            .map_err(|e| format!("{}: {e}", output.path.display()))?;
        files.push(output.path.clone());
    }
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
    match run_with(&options, chrono::Utc::now().date_naive()) {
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

    #[test]
    fn keep_existing_accepts_only_a_complete_set() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("set");
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let options = Options {
            keep_existing: true,
            ..parse(&args(&["--out", out.to_str().unwrap(), "--name", "server"])).unwrap()
        };
        let first = run_with(&options, today).unwrap();
        assert_eq!(first.files.len(), 3, "ca.crt, server.crt, server.key");
        assert_eq!(
            first.not_after,
            chrono::NaiveDate::from_ymd_opt(2027, 12, 7)
        );
        let ca = std::fs::read(out.join("ca.crt")).unwrap();
        // Complete: nothing written, nothing changed.
        let again = run_with(&options, today).unwrap();
        assert!(again.files.is_empty() && again.not_after.is_none());
        assert_eq!(std::fs::read(out.join("ca.crt")).unwrap(), ca);
        // Without the flag the same directory is refused.
        let strict = Options {
            keep_existing: false,
            ..options.clone()
        };
        assert!(run_with(&strict, today)
            .unwrap_err()
            .contains("already exists"));
        // Partial: refused even with the flag, and nothing is added.
        std::fs::remove_file(out.join("server.key")).unwrap();
        assert!(run_with(&options, today)
            .unwrap_err()
            .contains("already exists"));
        assert!(!out.join("server.key").exists());
    }
}
