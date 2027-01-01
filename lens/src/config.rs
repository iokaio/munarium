// SPDX-License-Identifier: Apache-2.0

//! Service configuration from `LENS_*` environment variables.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

/// Backend selected for one stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StageBackend {
    /// The stage is not served. Its route returns `inference_unavailable`.
    #[default]
    Disabled,
    /// The deterministic reference backend. Not a retrieval model.
    Reference,
    /// gte ModernBERT on ONNX, CPU.
    #[cfg(feature = "gte")]
    Gte,
}

/// Requested execution device. CUDA cannot be served until a CUDA backend is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Device {
    #[default]
    Auto,
    Cpu,
    Cuda,
}

impl Device {
    /// Resolve the requested device using a content-free CUDA availability probe.
    /// Explicit CUDA never falls back to CPU.
    pub(crate) fn resolve(self, probe_cuda: impl FnOnce() -> bool) -> Option<Self> {
        match self {
            Self::Cpu => Some(Self::Cpu),
            Self::Auto => Some(if probe_cuda() { Self::Cuda } else { Self::Cpu }),
            Self::Cuda => probe_cuda().then_some(Self::Cuda),
        }
    }
}

/// A verified artifact directory for a model-backed stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageArtifacts {
    /// Operator-supplied directory holding `lens-manifest.json` and the files
    /// it lists. Mount it read-only.
    pub directory: PathBuf,
    /// Expected SHA-256 of the manifest file's exact bytes.
    pub manifest_sha256: [u8; 32],
}

/// Request, batch and admission bounds, applied per stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Largest accepted request body in bytes.
    pub max_body_bytes: usize,
    /// Most embedding inputs or rerank documents in one request.
    pub max_items: usize,
    /// Most tokens in one embedding input or one query and document pair.
    pub max_input_tokens: usize,
    /// Most tokens across one request.
    pub max_batch_tokens: usize,
    /// Maximum padded token positions in a single model call.
    pub max_call_tokens: usize,
    /// Concurrent executions per stage.
    pub max_in_flight: usize,
    /// Requests allowed to wait for an execution slot per stage.
    pub max_queue: usize,
    /// Longest a request waits for an execution slot.
    pub queue_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_body_bytes: 256 * 1024,
            max_items: 64,
            max_input_tokens: 512,
            max_batch_tokens: 16_384,
            max_call_tokens: 512,
            max_in_flight: 4,
            max_queue: 16,
            queue_timeout: Duration::from_millis(1_000),
        }
    }
}

/// Certificate and key files for the TLS listener, read at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    /// PEM file holding the leaf certificate first, then any intermediates.
    pub cert_file: PathBuf,
    /// PEM file holding one private key that matches the leaf.
    pub key_file: PathBuf,
}

/// Complete service configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub listen: SocketAddr,
    /// TLS for the listener. `None` serves plain HTTP. Read from the
    /// environment, this is `Some` unless `LENS_TLS=disabled`; the
    /// `Default` value is the plaintext loopback scaffold used by the library.
    pub tls: Option<TlsFiles>,
    /// Permit an unauthenticated listener on an isolated development network.
    pub allow_unauthenticated_non_loopback: bool,
    /// Read the pool's service bearer from this mounted file at startup.
    pub service_bearer_file: Option<PathBuf>,
    pub embedding: StageBackend,
    pub reranking: StageBackend,
    /// Requested execution device.
    pub device: Device,
    /// Processor threads available to each configured model session.
    pub model_threads: usize,
    /// Dimension of the reference embedding backend.
    pub reference_dimensions: usize,
    /// Artifacts of a model-backed embedding stage.
    pub embedding_artifacts: Option<StageArtifacts>,
    /// Artifacts of a model-backed reranking stage.
    pub reranking_artifacts: Option<StageArtifacts>,
    /// Bundled model root beside the executable, when present.
    pub bundled_models: Option<PathBuf>,
    pub limits: Limits,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787),
            tls: None,
            allow_unauthenticated_non_loopback: false,
            service_bearer_file: None,
            embedding: StageBackend::Disabled,
            reranking: StageBackend::Disabled,
            device: Device::Auto,
            model_threads: 1,
            reference_dimensions: 1024,
            embedding_artifacts: None,
            reranking_artifacts: None,
            bundled_models: None,
            limits: Limits::default(),
        }
    }
}

/// Invalid configuration. Names the variable, never its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub variable: &'static str,
    pub expected: &'static str,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: expected {}", self.variable, self.expected)
    }
}

impl std::error::Error for ConfigError {}

const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_DIMENSIONS: usize = 4096;

fn number(
    get: &impl Fn(&str) -> Option<String>,
    variable: &'static str,
    min: usize,
    max: usize,
    expected: &'static str,
    default: usize,
) -> Result<usize, ConfigError> {
    let Some(value) = get(variable) else {
        return Ok(default);
    };
    match value.trim().parse::<usize>() {
        Ok(parsed) if (min..=max).contains(&parsed) => Ok(parsed),
        _ => Err(ConfigError { variable, expected }),
    }
}

fn expected_backends(_variable: &str) -> &'static str {
    if cfg!(feature = "gte") {
        "disabled, reference or gte"
    } else {
        "disabled or reference"
    }
}

fn backend(
    get: &impl Fn(&str) -> Option<String>,
    variable: &'static str,
) -> Result<StageBackend, ConfigError> {
    match get(variable).as_deref().map(str::trim) {
        None | Some("disabled") => Ok(StageBackend::Disabled),
        Some("reference") => Ok(StageBackend::Reference),
        #[cfg(feature = "gte")]
        Some("gte") => Ok(StageBackend::Gte),
        Some(_) => Err(ConfigError {
            variable,
            expected: expected_backends(variable),
        }),
    }
}

/// Parse a lowercase 64-character hex SHA-256.
pub(crate) fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut digest = [0u8; 32];
    for (index, [high, low]) in bytes.as_chunks::<2>().0.iter().enumerate() {
        digest[index] = (nibble(*high)? << 4) | nibble(*low)?;
    }
    Some(digest)
}

const DIGEST_EXPECTED: &str = "the manifest's lowercase hex SHA-256";

/// Read a stage's artifact directory and manifest digest. Both or neither
/// must be set, and both are required when `required` is true. With a
/// bundle the directory is `<cache>/<bundle>` and must not also be set.
fn artifacts(
    get: &impl Fn(&str) -> Option<String>,
    directory_variable: &'static str,
    digest_variable: &'static str,
    required: bool,
) -> Result<Option<StageArtifacts>, ConfigError> {
    let directory = get(directory_variable).filter(|value| !value.trim().is_empty());
    let digest = get(digest_variable);
    match (directory, digest) {
        (None, None) if !required => Ok(None),
        (None, _) => Err(ConfigError {
            variable: directory_variable,
            expected: "an artifact directory for the model-backed stage",
        }),
        (Some(_), None) => Err(ConfigError {
            variable: digest_variable,
            expected: DIGEST_EXPECTED,
        }),
        (Some(directory), Some(digest)) => Ok(Some(StageArtifacts {
            directory: PathBuf::from(directory.trim()),
            manifest_sha256: parse_sha256(digest.trim()).ok_or(ConfigError {
                variable: digest_variable,
                expected: DIGEST_EXPECTED,
            })?,
        })),
    }
}

const CERT_EXPECTED: &str = "a PEM certificate file, or LENS_TLS=disabled for plain HTTP";
const KEY_EXPECTED: &str = "a PEM private key file, or LENS_TLS=disabled for plain HTTP";
const UNSET_WHEN_DISABLED: &str = "unset when LENS_TLS=disabled";

/// Read the listener's transport. TLS is the default and needs both files;
/// `disabled` is the only way to plain HTTP and takes no certificate setting,
/// so a half-finished change cannot pass as an encrypted listener.
fn tls(get: &impl Fn(&str) -> Option<String>) -> Result<Option<TlsFiles>, ConfigError> {
    let file = |variable| get(variable).filter(|value| !value.trim().is_empty());
    let cert = file("LENS_TLS_CERT_FILE");
    let key = file("LENS_TLS_KEY_FILE");
    match get("LENS_TLS").as_deref().map(str::trim) {
        None | Some("enabled") => match (cert, key) {
            (None, _) => Err(ConfigError {
                variable: "LENS_TLS_CERT_FILE",
                expected: CERT_EXPECTED,
            }),
            (_, None) => Err(ConfigError {
                variable: "LENS_TLS_KEY_FILE",
                expected: KEY_EXPECTED,
            }),
            (Some(cert), Some(key)) => Ok(Some(TlsFiles {
                cert_file: PathBuf::from(cert.trim()),
                key_file: PathBuf::from(key.trim()),
            })),
        },
        Some("disabled") => {
            for (variable, value) in [("LENS_TLS_CERT_FILE", &cert), ("LENS_TLS_KEY_FILE", &key)] {
                if value.is_some() {
                    return Err(ConfigError {
                        variable,
                        expected: UNSET_WHEN_DISABLED,
                    });
                }
            }
            Ok(None)
        }
        Some(_) => Err(ConfigError {
            variable: "LENS_TLS",
            expected: "enabled or disabled",
        }),
    }
}

fn is_model_backed(backend: StageBackend) -> bool {
    match backend {
        StageBackend::Disabled | StageBackend::Reference => false,
        #[cfg(feature = "gte")]
        StageBackend::Gte => true,
    }
}

impl Config {
    /// Read configuration from the process environment and locate bundled models.
    pub fn from_env() -> Result<Self, ConfigError> {
        let root = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("models")))
            .filter(|p| p.is_dir());
        Self::from_lookup_with_models(|name| std::env::var(name).ok(), root)
    }

    /// Read configuration through `get`, which returns a variable's value.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        Self::from_lookup_with_models(get, None)
    }

    fn from_lookup_with_models(
        get: impl Fn(&str) -> Option<String>,
        bundled_models: Option<PathBuf>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let limits = Limits::default();
        let host = match get("LENS_HOST") {
            None => defaults.listen.ip(),
            Some(value) => value.trim().parse::<IpAddr>().map_err(|_| ConfigError {
                variable: "LENS_HOST",
                expected: "an IP address",
            })?,
        };
        let port = number(&get, "LENS_PORT", 0, 65_535, "a port number", 8787)?;
        let tls = tls(&get)?;
        let allow = match get("LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK").as_deref() {
            None | Some("0") => false,
            Some("1") => true,
            Some(_) => {
                return Err(ConfigError {
                    variable: "LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK",
                    expected: "0 or 1",
                });
            }
        };
        let queue_timeout_ms = number(
            &get,
            "LENS_QUEUE_TIMEOUT_MS",
            1,
            60_000,
            "milliseconds from 1 to 60000",
            1_000,
        )?;
        let device = match get("LENS_DEVICE").as_deref() {
            None | Some("auto") => Device::Auto,
            Some("cpu") => Device::Cpu,
            Some("cuda") => Device::Cuda,
            Some(_) => {
                return Err(ConfigError {
                    variable: "LENS_DEVICE",
                    expected: "auto, cpu or cuda",
                });
            }
        };
        let max_input_tokens = number(
            &get,
            "LENS_MAX_INPUT_TOKENS",
            1,
            1_048_576,
            "an integer from 1 to 1048576",
            limits.max_input_tokens,
        )?;
        let max_batch_tokens = number(
            &get,
            "LENS_MAX_BATCH_TOKENS",
            1,
            16_777_216,
            "an integer from 1 to 16777216",
            limits.max_batch_tokens,
        )?;
        let longest = max_input_tokens.min(max_batch_tokens);
        let default_backend = |variable: &str| {
            get(variable).or_else(|| bundled_models.as_ref().map(|_| "gte".to_owned()))
        };
        let embedding = backend(&default_backend, "LENS_EMBEDDING_BACKEND")?;
        let reranking = backend(&default_backend, "LENS_RERANKING_BACKEND")?;
        let sessions = [embedding, reranking]
            .into_iter()
            .filter(|s| is_model_backed(*s))
            .count();
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        Ok(Self {
            model_threads: number(
                &get,
                "LENS_MODEL_THREADS",
                1,
                1024,
                "an integer from 1 to 1024",
                threads.checked_div(sessions).unwrap_or(1).clamp(1, 1024),
            )?,
            // The range check above keeps the port within u16.
            listen: SocketAddr::new(host, port as u16),
            tls,
            allow_unauthenticated_non_loopback: allow,
            service_bearer_file: get("LENS_SERVICE_BEARER_FILE").map(PathBuf::from),
            device,
            embedding,
            reranking,
            embedding_artifacts: artifacts(
                &get,
                "LENS_EMBEDDING_ARTIFACTS",
                "LENS_EMBEDDING_MANIFEST_SHA256",
                is_model_backed(embedding) && bundled_models.is_none(),
            )?,
            reranking_artifacts: artifacts(
                &get,
                "LENS_RERANKING_ARTIFACTS",
                "LENS_RERANKING_MANIFEST_SHA256",
                is_model_backed(reranking) && bundled_models.is_none(),
            )?,
            bundled_models,
            reference_dimensions: number(
                &get,
                "LENS_REFERENCE_DIMENSIONS",
                1,
                MAX_DIMENSIONS,
                "an integer from 1 to 4096",
                defaults.reference_dimensions,
            )?,
            limits: Limits {
                max_body_bytes: number(
                    &get,
                    "LENS_MAX_BODY_BYTES",
                    1,
                    MAX_BODY_BYTES,
                    "bytes from 1 to 16777216",
                    limits.max_body_bytes,
                )?,
                max_items: number(
                    &get,
                    "LENS_MAX_ITEMS",
                    1,
                    4_096,
                    "an integer from 1 to 4096",
                    limits.max_items,
                )?,
                max_input_tokens,
                max_batch_tokens,
                max_call_tokens: number(
                    &get,
                    "LENS_MAX_CALL_TOKENS",
                    longest,
                    max_batch_tokens,
                    "at least the smaller input or request limit and at most the request limit",
                    longest,
                )?,
                max_in_flight: number(
                    &get,
                    "LENS_MAX_IN_FLIGHT",
                    1,
                    1_024,
                    "an integer from 1 to 1024",
                    limits.max_in_flight,
                )?,
                max_queue: number(
                    &get,
                    "LENS_MAX_QUEUE",
                    0,
                    65_536,
                    "an integer from 0 to 65536",
                    limits.max_queue,
                )?,
                queue_timeout: Duration::from_millis(queue_timeout_ms as u64),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read `pairs` exactly as given, with no transport opt-out added.
    fn lookup_exact(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        Config::from_lookup(move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        })
    }

    /// Read `pairs` with the explicit plain HTTP opt-out, unless they set a
    /// transport variable themselves.
    fn lookup(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        if pairs.iter().any(|(name, _)| name.starts_with("LENS_TLS")) {
            return lookup_exact(pairs);
        }
        let mut pairs = pairs.to_vec();
        pairs.push(("LENS_TLS", "disabled"));
        lookup_exact(&pairs)
    }

    #[test]
    fn model_threads_are_positive_and_bounded() {
        assert!(lookup(&[]).unwrap().model_threads >= 1);
        assert_eq!(
            lookup(&[("LENS_MODEL_THREADS", "3")])
                .unwrap()
                .model_threads,
            3
        );
        for n in ["0", "1025"] {
            assert_eq!(
                lookup(&[("LENS_MODEL_THREADS", n)]).unwrap_err().variable,
                "LENS_MODEL_THREADS"
            );
        }
    }

    #[test]
    fn call_token_limits_cover_every_legal_single_row() {
        let mut vars = vec![
            ("LENS_MAX_INPUT_TOKENS", "9"),
            ("LENS_MAX_BATCH_TOKENS", "22"),
        ];
        assert_eq!(lookup(&vars).unwrap().limits.max_call_tokens, 9);
        for (value, ok) in [("8", false), ("9", true), ("22", true), ("23", false)] {
            vars.push(("LENS_MAX_CALL_TOKENS", value));
            assert_eq!(lookup(&vars).is_ok(), ok);
            vars.pop();
        }
        assert_eq!(
            lookup(&[("LENS_MAX_BATCH_TOKENS", "7")])
                .unwrap()
                .limits
                .max_call_tokens,
            7
        );
    }

    #[test]
    fn tls_is_the_default_and_needs_both_files() {
        for (pairs, variable) in [
            (&[][..], "LENS_TLS_CERT_FILE"),
            (&[("LENS_TLS", "enabled")][..], "LENS_TLS_CERT_FILE"),
            (
                &[("LENS_TLS_KEY_FILE", "/run/tls/lens.key")][..],
                "LENS_TLS_CERT_FILE",
            ),
            (
                &[("LENS_TLS_CERT_FILE", "/run/tls/lens.crt")][..],
                "LENS_TLS_KEY_FILE",
            ),
            (
                &[
                    ("LENS_TLS_CERT_FILE", " "),
                    ("LENS_TLS_KEY_FILE", "/run/tls/lens.key"),
                ][..],
                "LENS_TLS_CERT_FILE",
            ),
        ] {
            let error = lookup_exact(pairs).unwrap_err();
            assert_eq!(error.variable, variable);
            assert!(error.to_string().contains("LENS_TLS=disabled"), "{error}");
        }
        let config = lookup_exact(&[
            ("LENS_TLS_CERT_FILE", "/run/tls/lens.crt"),
            ("LENS_TLS_KEY_FILE", "/run/tls/lens.key"),
        ])
        .unwrap();
        assert_eq!(
            config.tls,
            Some(TlsFiles {
                cert_file: PathBuf::from("/run/tls/lens.crt"),
                key_file: PathBuf::from("/run/tls/lens.key"),
            })
        );
    }

    #[test]
    fn plain_http_needs_the_explicit_opt_out_and_no_certificate_setting() {
        assert_eq!(lookup_exact(&[("LENS_TLS", "disabled")]).unwrap().tls, None);
        for (name, value) in [
            ("LENS_TLS_CERT_FILE", "/run/tls/lens.crt"),
            ("LENS_TLS_KEY_FILE", "/run/tls/lens.key"),
        ] {
            let error = lookup_exact(&[("LENS_TLS", "disabled"), (name, value)]).unwrap_err();
            assert_eq!(error.variable, name);
            assert!(!error.to_string().contains(value));
        }
        for value in ["off", "Disabled", "0", "optional"] {
            let error = lookup_exact(&[("LENS_TLS", value)]).unwrap_err();
            assert_eq!(error.variable, "LENS_TLS");
            assert!(!error.to_string().contains(value));
        }
    }

    #[test]
    fn defaults_to_loopback_with_both_stages_disabled() {
        assert_eq!(lookup(&[]).unwrap(), Config::default());
        assert!(Config::default().listen.ip().is_loopback());
    }

    #[test]
    fn reads_stage_backends_and_limits() {
        let config = lookup(&[
            ("LENS_PORT", "9000"),
            ("LENS_EMBEDDING_BACKEND", "reference"),
            ("LENS_RERANKING_BACKEND", "disabled"),
            ("LENS_REFERENCE_DIMENSIONS", "256"),
            ("LENS_MAX_ITEMS", "8"),
            ("LENS_MAX_QUEUE", "0"),
            ("LENS_QUEUE_TIMEOUT_MS", "250"),
        ])
        .unwrap();
        assert_eq!(config.listen.port(), 9000);
        assert_eq!(config.embedding, StageBackend::Reference);
        assert_eq!(config.reranking, StageBackend::Disabled);
        assert_eq!(config.reference_dimensions, 256);
        assert_eq!(config.limits.max_items, 8);
        assert_eq!(config.limits.max_queue, 0);
        assert_eq!(config.limits.queue_timeout, Duration::from_millis(250));
    }

    #[test]
    fn validates_device_without_echoing_bad_values() {
        assert_eq!(lookup(&[]).unwrap().device, Device::Auto);
        assert_eq!(
            lookup(&[("LENS_DEVICE", "auto")]).unwrap().device,
            Device::Auto
        );
        assert_eq!(
            lookup(&[("LENS_DEVICE", "cpu")]).unwrap().device,
            Device::Cpu
        );
        assert_eq!(
            lookup(&[("LENS_DEVICE", "cuda")]).unwrap().device,
            Device::Cuda
        );
        let error = lookup(&[("LENS_DEVICE", "private-device")]).unwrap_err();
        assert_eq!(error.variable, "LENS_DEVICE");
        assert!(!error.to_string().contains("private-device"));
    }

    #[test]
    fn resolves_device_without_a_gpu() {
        assert_eq!(Device::Auto.resolve(|| true), Some(Device::Cuda));
        assert_eq!(Device::Auto.resolve(|| false), Some(Device::Cpu));
        assert_eq!(Device::Cuda.resolve(|| true), Some(Device::Cuda));
        assert_eq!(Device::Cuda.resolve(|| false), None);
        assert_eq!(
            Device::Cpu.resolve(|| panic!("CPU must not probe CUDA")),
            Some(Device::Cpu)
        );
    }

    #[test]
    fn reads_artifacts_in_pairs_with_a_lowercase_digest() {
        let digest = "ab".repeat(32);
        let config = lookup(&[
            ("LENS_EMBEDDING_ARTIFACTS", "/srv/lens/embedding"),
            ("LENS_EMBEDDING_MANIFEST_SHA256", &digest),
        ])
        .unwrap();
        let artifacts = config.embedding_artifacts.unwrap();
        assert_eq!(artifacts.directory, PathBuf::from("/srv/lens/embedding"));
        assert_eq!(artifacts.manifest_sha256, [0xab; 32]);
        assert_eq!(config.reranking_artifacts, None);
        let upper = "AB".repeat(32);
        let error = lookup(&[
            ("LENS_EMBEDDING_ARTIFACTS", "/srv/lens/embedding"),
            ("LENS_EMBEDDING_MANIFEST_SHA256", &upper),
        ])
        .unwrap_err();
        assert_eq!(error.variable, "LENS_EMBEDDING_MANIFEST_SHA256");
        assert!(!error.to_string().contains(&upper));
        // Each half of a pair needs the other; errors carry no value.
        let error = lookup(&[("LENS_RERANKING_ARTIFACTS", "/srv/lens/reranker")]).unwrap_err();
        assert_eq!(error.variable, "LENS_RERANKING_MANIFEST_SHA256");
        assert!(!error.to_string().contains("/srv/lens"));
        let error = lookup(&[("LENS_EMBEDDING_MANIFEST_SHA256", &digest)]).unwrap_err();
        assert_eq!(error.variable, "LENS_EMBEDDING_ARTIFACTS");
    }

    #[cfg(feature = "gte")]
    #[test]
    fn gte_needs_artifacts() {
        let error = lookup(&[("LENS_RERANKING_BACKEND", "gte")]).unwrap_err();
        assert_eq!(error.variable, "LENS_RERANKING_ARTIFACTS");
    }

    #[cfg(feature = "gte")]
    #[test]
    fn bundled_models_enable_both_stages_and_allow_explicit_overrides() {
        let root = PathBuf::from("models");
        let config = Config::from_lookup_with_models(
            |name| (name == "LENS_TLS").then(|| "disabled".to_owned()),
            Some(root.clone()),
        )
        .unwrap();
        assert_eq!(config.embedding, StageBackend::Gte);
        assert_eq!(config.reranking, StageBackend::Gte);
        assert_eq!(config.bundled_models, Some(root.clone()));
        assert!(config.embedding_artifacts.is_none());
        let digest = "ab".repeat(32);
        let config = Config::from_lookup_with_models(
            |name| match name {
                "LENS_EMBEDDING_ARTIFACTS" => Some("override".to_owned()),
                "LENS_EMBEDDING_MANIFEST_SHA256" => Some(digest.clone()),
                "LENS_TLS" => Some("disabled".to_owned()),
                _ => None,
            },
            Some(root),
        )
        .unwrap();
        assert_eq!(
            config.embedding_artifacts.unwrap().directory,
            PathBuf::from("override")
        );
    }

    #[test]
    fn names_the_invalid_variable_without_its_value() {
        for (name, value) in [
            ("LENS_EMBEDDING_BACKEND", "onnx"),
            ("LENS_REFERENCE_DIMENSIONS", "99999"),
            ("LENS_MAX_IN_FLIGHT", "-7"),
            ("LENS_PORT", "70000"),
            ("LENS_HOST", "localhost"),
            ("LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK", "yes"),
        ] {
            let error = lookup(&[(name, value)]).unwrap_err();
            assert_eq!(error.variable, name);
            assert!(!error.to_string().contains(value));
        }
        for name in [
            "LENS_REFERENCE_DIMENSIONS",
            "LENS_MAX_ITEMS",
            "LENS_MAX_IN_FLIGHT",
        ] {
            assert_eq!(lookup(&[(name, "0")]).unwrap_err().variable, name);
        }
    }
}
