// SPDX-License-Identifier: Apache-2.0
// Test-only. A changed observation must fail whether it closes a gap or breaks a rule.
pub fn verify(product: &str, group: &str, observed: &[(&str, bool)]) {
    let profile: serde_json::Value =
        serde_json::from_str(include_str!("telemetry-profile.json")).unwrap();
    assert_eq!(profile["version"], 1);
    assert_eq!(
        profile["headers"],
        serde_json::json!([
            "x-munarium-request-id",
            "x-request-id",
            "traceparent",
            "tracestate"
        ])
    );
    let column = profile["products"]
        .as_array()
        .unwrap()
        .iter()
        .position(|p| p == product)
        .unwrap();
    let rules = profile[if group == "server_only" {
        "server_only"
    } else {
        "rules"
    }]
    .as_object()
    .unwrap();
    let expected: std::collections::BTreeMap<_, _> = rules
        .iter()
        .filter(|(name, _)| {
            if product != "lens" && name.as_str() == "log.trace" {
                return group == "trace_fields";
            }
            // Startup has no tenant or client problem. Observe these fields on
            // a captured event in telemetry_profile_tenant_and_problem instead.
            if product != "lens"
                && matches!(name.as_str(), "log.redact" | "log.tenant" | "log.error")
            {
                return group == "request_fields";
            }
            group == "server_only" || name.starts_with(&format!("{group}."))
        })
        .map(|(name, state)| {
            let status = if group == "server_only" {
                state
            } else {
                &state[column]
            };
            assert!(matches!(
                status.as_str(),
                Some("met" | "T2" | "T3" | "T4" | "T5" | "T6" | "T7")
            ));
            (name.as_str(), status == "met")
        })
        .collect();
    let actual: std::collections::BTreeMap<_, _> = observed.iter().copied().collect();
    assert!(!expected.is_empty());
    assert_eq!(
        actual.len(),
        observed.len(),
        "duplicate telemetry observation"
    );
    assert!(
        actual.keys().eq(expected.keys()),
        "{product} {group} observations do not cover the profile"
    );
    for (&key, &met) in &expected {
        if let Some(change) = mismatch(met, actual[key]) {
            panic!("{product} {key}: {change}. Review the profile and its gap list.");
        }
        // Invert this observation. A changed output must fail for this rule.
        let change = if met { "rule broke" } else { "gap closed" };
        assert_eq!(mismatch(met, !actual[key]), Some(change), "{key}");
    }
}

fn mismatch(expected: bool, observed: bool) -> Option<&'static str> {
    match (expected, observed) {
        (true, false) => Some("rule broke"),
        (false, true) => Some("gap closed"),
        _ => None,
    }
}
