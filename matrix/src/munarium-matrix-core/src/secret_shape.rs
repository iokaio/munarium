// SPDX-License-Identifier: Apache-2.0
//! Shared checks for fields that must carry non-secret metadata.

/// Normalize non-secret setting keys for sensitive-name comparisons.
pub fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Whether a normalized setting key names secret material.
pub fn sensitive_key(key: &str) -> bool {
    const SENSITIVE: &[&str] = &[
        "password",
        "secret",
        "token",
        "authorization",
        "apikey",
        "privatekey",
        "credential",
        "signature",
    ];
    key == "sas" || SENSITIVE.iter().any(|part| key.contains(part))
}

/// Detect userinfo in an absolute URL or a bare `user:pass@host` setting.
pub fn carries_userinfo(value: &str) -> bool {
    let Some((_, rest)) = value.split_once("://") else {
        return value
            .split_once('@')
            .is_some_and(|(userinfo, _)| userinfo.contains(':') && !userinfo.contains('/'));
    };
    rest.split(['/', '?', '#'])
        .next()
        .is_some_and(|authority| authority.contains('@'))
}
