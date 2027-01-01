// SPDX-License-Identifier: Apache-2.0
//! Operator configuration must be validated before the service touches PostgreSQL.
use serde_json::json;
use std::process::Command;

#[test]
fn audit_export_configuration_precedes_database_startup() {
    let path = std::env::temp_dir().join(format!("matrix-audit-{}.json", uuid::Uuid::new_v4()));
    let run = |destination| {
        let file = json!({"version":1,"destinations":[destination]});
        std::fs::write(&path, file.to_string()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_munarium-matrix"));
        command.env_clear();
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        command
            .env("TOKIO_WORKER_THREADS", "1")
            .env("MUNARIUM_MATRIX_DATABASE_URL", "invalid-url")
            .env("MUNARIUM_MATRIX_AUTH_MODE", "disabled")
            .env("MUNARIUM_MATRIX_TLS", "disabled")
            .env("MUNARIUM_MATRIX_ROLE", "control")
            .env("MUNARIUM_MATRIX_AUDIT_EXPORT_FILE", &path)
            .env("TEST_JOURNAL_KEY", "test-only-marker")
            .output()
            .unwrap()
    };
    let mut dest = json!({"name":"logs","form":"https","address":"https://127.0.0.1/audit",
        "credential":{"env":"TEST_JOURNAL_KEY"}});
    let good = run(dest.clone());
    dest["credential"] = serde_json::Value::Null;
    let bad = run(dest);
    std::fs::remove_file(path).unwrap();
    assert_eq!(
        good.status.code(),
        Some(1),
        "a valid file reaches database setup"
    );
    assert_eq!(
        bad.status.code(),
        Some(2),
        "null credential must fail configuration"
    );
    for output in [bad.stdout, bad.stderr] {
        assert!(!String::from_utf8_lossy(&output).contains("test-only-marker"));
    }
}
