// SPDX-License-Identifier: Apache-2.0
//! Startup diagnostics for the environment namespace shared across the suite.

use super::{Kind, GROUPS, MATRIX_CONSOLE_TOKEN_REF};
use std::{borrow::Cow, env};

// Names read by Matrix, client and demo code, and the repository's deployment,
// compatibility and test tools. The list is local so the Server can build
// without the other components in its checkout.
const SHARED_SUFFIXES: &[&str] = &[
    "ABSENT_FIXTURE",
    "API_TOKEN",
    "BASE_URL",
    "CLUSTER_CONF_UNSET_KEY",
    "COMPAT_CANDIDATE",
    "COMPAT_MCP_MGMT",
    "COMPAT_MCP_PORT",
    "FIXTURE",
    "GRPC_URL",
    "HOST_GATEWAY",
    "HOST_GRPC",
    "HOST_HTTP",
    "HOST_MINIO",
    "HOST_MINIO_UI",
    "HOST_OPS",
    "IMAGE",
    "JSON_ARTIFACT_READ",
    "JSON_ARTIFACT_WRITE",
    "LIVE_PROVIDER_TESTS",
    "MATRIX_ADMIN",
    "MATRIX_AUTH_MODE",
    "MATRIX_CA_BUNDLE_FILE",
    "MATRIX_COMPOSE_SEAL_TOKEN",
    "MATRIX_COMPOSE_SERVER_URL",
    "MATRIX_DATABASE_URL",
    "MATRIX_DB_MAX_CONNS",
    "MATRIX_DOCSOURCE_TEST_DATABASE_URL",
    "MATRIX_DYNAMODB_LOCAL",
    "MATRIX_EGRESS_DEFAULT_DENY",
    "MATRIX_FILE_ROOT",
    "MATRIX_FOLDER_ROOT",
    "MATRIX_GRPC_ADDR",
    "MATRIX_HOST_GRPC",
    "MATRIX_HOST_HTTP",
    "MATRIX_HOST_OPS",
    "MATRIX_HTTP_ADDR",
    "MATRIX_INSTANCE_ID",
    "MATRIX_JOB_LEASE_SECS",
    "MATRIX_LIVE_OTHER_TENANT_TOKEN",
    "MATRIX_LIVE_SERVER_TOKEN",
    "MATRIX_LIVE_SERVER_URL",
    "MATRIX_LIVE_TENANT",
    "MATRIX_LOG",
    "MATRIX_LOG_FORMAT",
    "MATRIX_MAX_CONCURRENCY",
    "MATRIX_MEASURE_AS_OF",
    "MATRIX_MEASURE_CONTRACT",
    "MATRIX_MEASURE_N",
    "MATRIX_MEASURE_OUT",
    "MATRIX_MEASURE_QUESTION",
    "MATRIX_MEASURE_SERVER_PROFILE",
    "MATRIX_MEASURE_SERVER_RUNBOOK",
    "MATRIX_MEASURE_SERVER_TOKEN",
    "MATRIX_MEASURE_SERVER_UID",
    "MATRIX_MEASURE_SERVER_URL",
    "MATRIX_OPERATOR_AUDIENCE",
    "MATRIX_OPERATOR_AUTH",
    "MATRIX_OPERATOR_ISSUER",
    "MATRIX_OPERATOR_JWKS_URL",
    "MATRIX_OPERATOR_MAP_FILE",
    "MATRIX_OPS_ADDR",
    "MATRIX_OUTBOUND_TLS",
    "MATRIX_PIN_ROOT",
    "MATRIX_PROMOTION_MIN_IDENTITY_PRECISION",
    "MATRIX_PROMOTION_MIN_VALUE_CONFORMANCE",
    "MATRIX_QUERY_DOCUMENT_FIXTURE",
    "MATRIX_ROLE",
    "MATRIX_ROOT",
    "MATRIX_SERVER_TOKEN",
    "MATRIX_SERVER_TOKEN_REF",
    "MATRIX_SERVER_URL",
    "MATRIX_STATIC_TOKEN_FILE",
    "MATRIX_STATIC_TOKENS",
    "MATRIX_TARGET_SERVER_VERSION",
    "MATRIX_TEST_ABSENT_VAR",
    "MATRIX_TEST_AUTHOR_OTHER_TOKEN",
    "MATRIX_TEST_AUTHOR_SOURCE_HOST",
    "MATRIX_TEST_DATABASE_URL",
    "MATRIX_TEST_FIXTURE",
    "MATRIX_TEST_GRPC",
    "MATRIX_TEST_HTTP",
    "MATRIX_TEST_MGMT_TOKEN",
    "MATRIX_TEST_MYSQL",
    "MATRIX_TEST_PAUSE_MS",
    "MATRIX_TEST_SOURCE_DB",
    "MATRIX_TEST_SOURCE_HOST",
    "MATRIX_TEST_SQLSERVER",
    "MATRIX_TEST_TENANT",
    "MATRIX_TEST_TOKEN",
    "MATRIX_TEST_URL",
    "MATRIX_TLS",
    "MATRIX_TLS_CERT_FILE",
    "MATRIX_TLS_KEY_FILE",
    "MATRIX_URL",
    "MATRIX_VALIDATION_CONTAINER_PREFIX",
    "MATRIX_WRITE_SCENARIOS",
    "MGMT_TOKEN",
    "NEVER_SET_KEY_VAR",
    "OLLAMA_FIXTURE_URL",
    "OLLAMA_GRPC_PORT",
    "OLLAMA_HTTP_PORT",
    "OLLAMA_PROXY_KEY",
    "OLLAMA_SERVER_ENDPOINT",
    "OPERATOR_PROVIDER",
    "OTHER_MGMT_TOKEN",
    "PDF_MEASURE_DIR",
    "PLATFORM_TEST_BINARY",
    "PLATFORM_TEST_DATABASE_URL",
    "PRESENT_FIXTURE",
    "READ_TOKEN",
    "REST_URL",
    "REV",
    "RW_TOKEN",
    "S06_CAPTURE_CHILD",
    "SEMANTIC_ENDPOINT",
    "SERVER_CONTRACT_DIR",
    "SERVER_HOST_HTTP",
    "SERVER_IMAGE",
    "SERVER_SOURCE",
    "SUPERVISION_CHILD",
    "TEST_CA_BUNDLE_FILE",
    "TEST_DATABASE_URL",
    "TEST_EXPECTED_TOKEN_TTL",
    "TEST_LENS_BEARER_FILE",
    "TEST_LENS_CA_FILE",
    "TEST_LENS_URL",
    "TEST_LINUX_APPLY_PROBE",
    "TEST_NOT_SET_EVER",
    "TEST_PROVIDER_KEY",
    "TEST_S3_ACCESS_KEY",
    "TEST_S3_BUCKET",
    "TEST_S3_ENDPOINT",
    "TEST_S3_REGION",
    "TEST_S3_SECRET_KEY",
    "TEST_WRONG_TLS_HOST",
    "TOKEN",
    "TURN_POLICY_FIXTURE_KEY",
    "UID",
    "USAGE_FIXTURE_KEY",
];

pub(crate) fn warn_unknown() {
    let references = credential_targets(|name| env::var(name).ok());
    for (name, _) in env::vars_os() {
        if is_unknown(&name.to_string_lossy(), &references) {
            tracing::warn!(event.name = crate::logging::UNKNOWN_SETTING, variable = %name.to_string_lossy(), "unknown MUNARIUM environment variable");
        }
    }
}

fn credential_targets(mut lookup: impl FnMut(&str) -> Option<String>) -> Vec<String> {
    let mut targets = Vec::new();
    for spec in GROUPS.iter().flat_map(|(_, entries, _)| *entries) {
        if !matches!(spec.kind, Kind::CredentialReference) {
            continue;
        }
        if let Some(reference) = lookup(spec.name) {
            let name = if spec.name == MATRIX_CONSOLE_TOKEN_REF.name {
                reference.trim()
            } else {
                reference.as_str()
            };
            if !name.starts_with("file:") {
                targets.push(name_key(name).into_owned());
            }
        }
    }
    if let Some(reference) = lookup(concat!("MUNARIUM_", "MATRIX_SERVER_TOKEN_REF")) {
        if let Some(name) = reference.trim().strip_prefix("env:") {
            targets.push(name_key(name).into_owned());
        }
    }
    targets
}

fn name_key(name: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(name.to_ascii_uppercase())
    } else {
        Cow::Borrowed(name)
    }
}

fn is_unknown(name: &str, references: &[String]) -> bool {
    let name = name_key(name);
    let name = name.as_ref();
    let Some(suffix) = name.strip_prefix("MUNARIUM_") else {
        return false;
    };
    !GROUPS
        .iter()
        .flat_map(|(_, entries, _)| *entries)
        .any(|spec| spec.name == name)
        && !SHARED_SUFFIXES.contains(&suffix)
        && !references.iter().any(|reference| reference == name)
        && !is_dynamic_suffix(suffix)
}

fn is_dynamic_suffix(name: &str) -> bool {
    // Provider configurations can name credentials before they are applied.
    // Matrix also qualifies bare credential references with its own prefix.
    if ["SECRET_", "MATRIX_SECRET_"].into_iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.is_empty())
    }) {
        return true;
    }

    // The local test tools construct these names from a UUID or process ID.
    ["DIAGNOSTIC_", "MATRIX_TEST_CONF_INITIAL_"]
        .into_iter()
        .any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        })
        || name
            .strip_prefix("OLLAMA_CONTRACT_KEY_")
            .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_names_keep_known_settings_and_flag_misspellings() {
        for name in [
            "MUNARIUM_CONSOLE_BOOTSTRAP",
            "MUNARIUM_MATRIX_PROMOTION_MIN_VALUE_CONFORMANCE",
            "MUNARIUM_MATRIX_MAX_CONCURRENCY",
            "MUNARIUM_OLLAMA_PROXY_KEY",
            "MUNARIUM_MATRIX_SECRET_CUSTOM_NAME",
            "MUNARIUM_SECRET_custom-provider.prod",
            "MUNARIUM_MATRIX_TEST_CONF_INITIAL_5e19e134582a47748f3cbed4b11a6ca5",
            "MUNARIUM_OLLAMA_CONTRACT_KEY_13",
            "LENS_HOST",
        ] {
            assert!(!is_unknown(name, &[]), "{name}");
        }

        for name in [
            "MUNARIUM_MATRIX_ROEL",
            "MUNARIUM_SECRT_OPENAI",
            "MUNARIUM_SECRET_",
            "MUNARIUM_TEST_DATABASE_ULR",
            "MUNARIUM_OLLAMA_CONTRACT_KEY_TYPO",
        ] {
            assert!(is_unknown(name, &[]), "{name}");
        }
        assert!(!is_unknown("munarium_store", &[]));
        assert_eq!(is_unknown("munarium_missing", &[]), cfg!(windows));
    }

    #[test]
    fn credential_references_recognize_named_targets_without_opening_files() {
        let targets = credential_targets(|key| {
            match key {
                "MUNARIUM_BLOB_SAS_REF" => Some("MUNARIUM_CUSTOM_BLOB_KEY"),
                "MUNARIUM_GCS_CREDENTIALS_REF" => Some("file:unused.json"),
                "MUNARIUM_MATRIX_CONSOLE_TOKEN_REF" => Some("  MUNARIUM_MATRIX_CUSTOM_BEARER  "),
                "MUNARIUM_MATRIX_SERVER_TOKEN_REF" => Some("env:MUNARIUM_CUSTOM_SERVER_KEY"),
                _ => None,
            }
            .map(str::to_owned)
        });
        assert_eq!(targets.len(), 3);
        for name in [
            "MUNARIUM_CUSTOM_BLOB_KEY",
            "MUNARIUM_MATRIX_CUSTOM_BEARER",
            "MUNARIUM_CUSTOM_SERVER_KEY",
        ] {
            assert!(!is_unknown(name, &targets), "{name}");
        }
        assert!(is_unknown("MUNARIUM_OTHER_BLOB_KEY", &targets));
    }
}
