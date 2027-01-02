// SPDX-License-Identifier: Apache-2.0
use super::Result;
use serde_json::Value;

// Check decoded fields, including references, before any record is written.
pub(super) fn check_credential(value: &Value) -> Result<()> {
    fn contains(value: &Value, token: &str) -> bool {
        match value {
            Value::String(s) => s.contains(token),
            Value::Array(a) => a.iter().any(|v| contains(v, token)),
            Value::Object(m) => m
                .iter()
                .any(|(k, v)| k.contains(token) || contains(v, token)),
            _ => false,
        }
    }
    if std::env::var("MUNARIUMCTL_TOKEN")
        .is_ok_and(|token| !token.is_empty() && contains(value, &token))
    {
        return Err("credential in evaluation data".into());
    }
    Ok(())
}
