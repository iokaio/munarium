// SPDX-License-Identifier: Apache-2.0
//! Startup failures end the process with one `startup error:` line and exit
//! status 1, never a panic (P15/R32). A listener that cannot bind is the
//! realistic case: before P15 an occupied port panicked `main` with exit
//! status 101 and a backtrace hint instead of an operator-readable error.

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// The server binary with a minimal, isolated configuration: memory store, no
/// authentication, nothing inherited from the caller's MUNARIUM_* variables.
/// The rest of the environment is kept (Windows sockets need `SystemRoot`).
/// These cases are about binding, not transport, so they set the explicit
/// plaintext opt-out; `listener_tls.rs` covers TLS (1.6.0).
fn server() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_munarium-server"));
    for (key, _) in std::env::vars() {
        if key.starts_with("MUNARIUM_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("MUNARIUM_STORE", "memory")
        .env("MUNARIUM_AUTH_MODE", "disabled")
        .env("MUNARIUM_TLS", "disabled")
        .env("MUNARIUM_OPS_ADDR", "127.0.0.1:0");
    cmd
}

fn static_token_config(input: Option<&str>) -> Output {
    let mut cmd = server();
    // The short capability key stops a valid static-token configuration at the
    // next check. This exercises startup ordering without opening a listener.
    cmd.arg("console-fleet")
        .env("MUNARIUM_AUTH_MODE", "static")
        .env("MUNARIUM_TOKEN_SECRET", "short");
    if let Some(input) = input {
        cmd.env("MUNARIUM_STATIC_TOKENS", input);
    }
    cmd.output().unwrap()
}

#[test]
fn static_token_role_startup_parsing() {
    for (input, expected) in [
        (
            None,
            "MUNARIUM_AUTH_MODE=static requires MUNARIUM_STATIC_TOKENS",
        ),
        (Some(""), "MUNARIUM_TOKEN_SECRET must be at least 32 bytes"),
        (
            Some("test-rw:tenant:rw,test-ro:tenant:ro,test-mgmt:tenant:mgmt"),
            "MUNARIUM_TOKEN_SECRET must be at least 32 bytes",
        ),
        (
            Some(" test-rw:tenant:rw "),
            "MUNARIUM_TOKEN_SECRET must be at least 32 bytes",
        ),
        (
            Some("::rw"),
            "MUNARIUM_TOKEN_SECRET must be at least 32 bytes",
        ),
        (Some("test:tenant"), "bad static token entry"),
        (Some("test:tenant:rw:extra"), "bad static token entry"),
        (Some("test:tenant:"), "bad static token role"),
        (Some("test:tenant:RW"), "bad static token role"),
        (Some("test:tenant: rw"), "bad static token role"),
        (Some("test:tenant:view"), "bad static token role"),
    ] {
        let output = static_token_config(input);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(expected), "expected {expected}: {stderr}");
    }
}

#[test]
fn static_token_role_diagnostics_omit_credential() {
    const MARKER: &str = "synthetic-static-credential";
    for (input, expected) in [
        (format!("{MARKER}:tenant"), "bad static token entry"),
        (format!("{MARKER}:tenant:view"), "bad static token role"),
        (format!("tenant:rw:{MARKER}"), "bad static token role"),
    ] {
        let output = static_token_config(Some(&input));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2));
        assert!(stderr.contains(expected), "missing {expected} diagnostic");
        assert!(
            !stderr.contains(MARKER) && !String::from_utf8_lossy(&output.stdout).contains(MARKER),
            "{expected} diagnostic includes the static credential"
        );
    }
}

fn assert_startup_error(out: &Output, expected: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains(expected), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

#[test]
fn an_occupied_rest_port_is_a_startup_error_not_a_panic() {
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = occupied.local_addr().unwrap();
    let out = server()
        .env("MUNARIUM_HTTP_ADDR", addr.to_string())
        .env("MUNARIUM_GRPC_ADDR", "disabled")
        .output()
        .unwrap();
    assert_startup_error(&out, &format!("startup error: bind {addr}"));
}

#[test]
fn an_occupied_grpc_port_is_a_startup_error_not_a_panic() {
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = occupied.local_addr().unwrap();
    let out = server()
        .env("MUNARIUM_HTTP_ADDR", "127.0.0.1:0")
        .env("MUNARIUM_GRPC_ADDR", addr.to_string())
        .output()
        .unwrap();
    assert_startup_error(&out, &format!("startup error: bind gRPC {addr}"));
}

/// Control: with free ports the same configuration starts and serves.
#[test]
fn free_ports_start_the_rest_plane() {
    let mut child = server()
        .env("MUNARIUM_HTTP_ADDR", "127.0.0.1:0")
        .env("MUNARIUM_GRPC_ADDR", "disabled")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.contains("REST plane listening") {
                let _ = tx.send(());
                return;
            }
        }
    });
    let started = rx.recv_timeout(Duration::from_secs(60));
    let _ = child.kill();
    let _ = child.wait();
    assert!(started.is_ok(), "the REST plane never reported listening");
}

#[test]
fn settings_reference_command_prints_registry_before_startup() {
    const MARKER: &str = "synthetic-reference-credential";
    let out = server()
        .arg("settings-reference")
        .env("MUNARIUM_STORE", "invalid-store")
        .env("MUNARIUM_STATIC_TOKENS", MARKER)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "settings-reference failed: {stderr}");
    let markdown = std::str::from_utf8(&out.stdout).expect("UTF-8 reference");
    assert!(markdown.starts_with("# Server settings\n"));
    assert!(markdown.contains("`MUNARIUM_REQUIRE_UID`"));
    assert!(markdown.contains("`MUNARIUM_STATIC_TOKENS`"));
    assert!(!markdown.contains(MARKER));
}

#[test]
fn unknown_munarium_env_warns_by_name_only_and_preserves_startup_behavior() {
    const SYNTHETIC_SECRET: &str = "synthetic-unknown-setting-value";
    const UNKNOWN_NAME: &str = "MUNARIUM_UNKNOWN_SETTING_CHECK";
    let out = server()
        .env("MUNARIUM_LOG", "warn")
        .env("MUNARIUM_STORE", "invalid-store")
        .env(UNKNOWN_NAME, SYNTHETIC_SECRET)
        .env("MUNARIUM_SECRET_LENS", "synthetic-lens-key")
        .env(
            "MUNARIUM_MATRIX_SECRET_SOURCE_READER",
            "synthetic-matrix-key",
        )
        .env(
            "MUNARIUM_MATRIX_CONSOLE_TOKEN_REF",
            "MUNARIUM_CONSOLE_MATRIX_BEARER",
        )
        .env("MUNARIUM_CONSOLE_MATRIX_BEARER", "synthetic-console-bearer")
        .env("MUNARIUM_MATRIX_ROLE", "all")
        .env("MUNARIUM_MATRIX_INSTANCE_ID", "matrix-a")
        .env("MUNARIUM_REST_URL", "https://127.0.0.1:8080")
        .env("MUNARIUM_HOST_HTTP", "18080")
        .env("MUNARIUM_TEST_DATABASE_URL", "postgres://unused/unused")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");

    assert_eq!(out.status.code(), Some(2), "{combined}");
    assert!(
        stderr.contains("MUNARIUM_STORE must be postgres|memory"),
        "{combined}"
    );
    assert!(
        combined.contains("unknown MUNARIUM environment variable")
            && combined.contains(UNKNOWN_NAME),
        "expected startup warning naming {UNKNOWN_NAME}: {combined}"
    );
    assert!(
        !combined.contains(SYNTHETIC_SECRET),
        "startup warning must not include unknown variable value: {combined}"
    );
    for allowed in [
        "MUNARIUM_SECRET_LENS",
        "MUNARIUM_MATRIX_SECRET_SOURCE_READER",
        "MUNARIUM_CONSOLE_MATRIX_BEARER",
        "MUNARIUM_MATRIX_ROLE",
        "MUNARIUM_MATRIX_INSTANCE_ID",
        "MUNARIUM_REST_URL",
        "MUNARIUM_HOST_HTTP",
        "MUNARIUM_TEST_DATABASE_URL",
    ] {
        assert!(
            !combined.contains(allowed),
            "known shared or dynamic variable {allowed} must not warn: {combined}"
        );
    }
}

#[test]
fn invalid_postgres_connection_options_keep_values_out_of_startup_output() {
    const MARKER: &str = "fictional-invalid-ssl-mode";
    let out = server()
        .env("MUNARIUM_STORE", "postgres")
        .env("MUNARIUM_SOURCE_STORE", "pg")
        .env(
            "MUNARIUM_DATABASE_URL",
            format!("postgres://127.0.0.1:1/fixture?sslmode={MARKER}"),
        )
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("startup error:"), "missing startup error");
    assert!(
        !stdout.contains(MARKER) && !stderr.contains(MARKER),
        "startup diagnostics include the connection option value"
    );
    assert!(
        stderr.contains("PostgreSQL") && stderr.contains("configuration"),
        "startup diagnostic must identify the PostgreSQL configuration failure"
    );
}

#[test]
fn custom_provider_secret_names_stay_quiet_while_prefix_typos_warn() {
    let quiet = [
        (
            "MUNARIUM_SECRET_CUSTOM_PROVIDER",
            "fictional-custom-provider-credential",
        ),
        (
            "MUNARIUM_SECRET_partner_key",
            "fictional-partner-provider-credential",
        ),
    ];
    let typos = [
        ("MUNARIUM_SECRET_", "fictional-empty-suffix-value"),
        ("MUNARIUM_SECRE_OPENAI", "fictional-prefix-typo-value"),
        ("MUNARIUM_SECRETS_OPENAI", "fictional-plural-prefix-value"),
    ];

    let mut cmd = server();
    cmd.env("MUNARIUM_LOG", "warn")
        .env("MUNARIUM_STORE", "invalid-store");
    for (name, value) in quiet.into_iter().chain(typos) {
        cmd.env(name, value);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");

    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr.contains("MUNARIUM_STORE must be postgres|memory"),
        "missing expected store validation diagnostic"
    );
    for (_, value) in quiet.into_iter().chain(typos) {
        assert!(
            !combined.contains(value),
            "startup output must omit environment variable values"
        );
    }
    for (name, _) in typos {
        let quoted = format!("\"{name}\"");
        assert!(
            combined.lines().any(|line| {
                line.contains("unknown MUNARIUM environment variable") && line.contains(&quoted)
            }),
            "expected startup warning for misspelled prefix or empty suffix {name}"
        );
    }
    for (name, _) in quiet {
        let quoted = format!("\"{name}\"");
        assert!(
            !combined.contains(&quoted),
            "custom provider credential {name} must not produce an unknown-variable warning"
        );
    }
}

#[test]
fn postgres_option_warning_omits_supplied_fields() {
    const KEY: &str = "fictional-option-name";
    const VALUE: &str = "fictional-option-value";
    let mut formats_with_details = Vec::new();
    for format in ["pretty", "json"] {
        let out = server()
            .env("MUNARIUM_LOG", "warn")
            .env("MUNARIUM_LOG_FORMAT", format)
            .env("MUNARIUM_STORE", "postgres")
            .env("MUNARIUM_SOURCE_STORE", "pg")
            .env(
                "MUNARIUM_DATABASE_URL",
                format!("postgres://127.0.0.1:1/fixture?{KEY}={VALUE}&sslmode=invalid"),
            )
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);

        assert_eq!(out.status.code(), Some(1));
        assert!(stderr.contains("startup error:"), "missing startup error");
        assert!(
            stdout.contains("ignoring unrecognized connect parameter")
                || stderr.contains("ignoring unrecognized connect parameter"),
            "missing PostgreSQL connection option warning in {format} output"
        );
        if [stdout, stderr]
            .iter()
            .any(|stream| stream.contains(KEY) || stream.contains(VALUE))
        {
            formats_with_details.push(format);
        }
    }
    assert!(
        formats_with_details.is_empty(),
        "PostgreSQL option warning includes supplied fields in {formats_with_details:?}"
    );
}

#[test]
fn grant_rule_diagnostic_names_tenant_and_rule_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("grants.json");
    std::fs::write(&path,r#"[{"tenant":"west","revision":1,"rules":[{
        "id":"payroll","application_id":"application-demo","purpose":"report",
        "principal":{"kind":"user","subject":"private-selector","issuer":"invalid","audience":"server"},
        "scopes":["query"],"access_level":1,"compartments":[],"runbooks":[],"max_ttl_secs":120
    }]}]"#).unwrap();
    // The occupied listener bounds this check even when policy loading is absent.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let out = server()
        .env("MUNARIUM_GRANT_POLICY_FILE", path)
        .env("MUNARIUM_GRPC_ADDR", "disabled")
        .env(
            "MUNARIUM_HTTP_ADDR",
            listener.local_addr().unwrap().to_string(),
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        stderr.contains("west") && stderr.contains("payroll"),
        "missing rule location"
    );
    assert!(!stderr.contains("private-selector"));
}
