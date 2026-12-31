// SPDX-License-Identifier: Apache-2.0
//! Usage categories that current provider replies carry. Documented fields that
//! leave the standard price unchanged are known; everything else stays unknown.

use munarium_core::money::{calculate, PriceSnapshot};
use munarium_providers::accounting;
use serde_json::{json, Value};

#[test]
fn anthropic_standard_metadata_allows_known_values_and_rejects_nonstandard_variants() {
    // Positive controls: standard price metadata variants that leave pricing unchanged.
    let valid_cases = [
        (
            "not_available geo with matching 5m cache creation",
            json!({"usage": {
                "input_tokens": 21, "output_tokens": 7,
                "cache_creation_input_tokens": 15, "cache_read_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 15, "ephemeral_1h_input_tokens": 0},
                "service_tier": "standard", "inference_geo": "not_available"
            }}),
            Some(36),
            Some(7),
        ),
        (
            "absent cache_creation_input_tokens with zero cache_creation counts",
            json!({"usage": {
                "input_tokens": 12, "output_tokens": 4,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0},
                "service_tier": "standard", "inference_geo": "global"
            }}),
            Some(12),
            Some(4),
        ),
    ];
    for (label, body, expected_in, expected_out) in valid_cases {
        let u = accounting::usage("anthropic", &body, false);
        assert_eq!((u.input, u.output), (expected_in, expected_out), "{label}");
        assert!(
            !u.unknown_categories,
            "{label} should have known cost basis"
        );
    }

    // Negative controls: any nonstandard value, nonzero 1h count, sum mismatch,
    // malformed parent count, extra key, or Anthropic keys on OpenAI stays unknown.
    let invalid_anthropic = [
        (
            "priority tier",
            json!({"usage": {"input_tokens": 10, "output_tokens": 2, "service_tier": "priority"}}),
        ),
        (
            "batch tier",
            json!({"usage": {"input_tokens": 10, "output_tokens": 2, "service_tier": "batch"}}),
        ),
        (
            "null tier",
            json!({"usage": {"input_tokens": 10, "output_tokens": 2, "service_tier": null}}),
        ),
        (
            "us geo",
            json!({"usage": {"input_tokens": 10, "output_tokens": 2, "inference_geo": "us"}}),
        ),
        (
            "numeric geo",
            json!({"usage": {"input_tokens": 10, "output_tokens": 2, "inference_geo": 1}}),
        ),
        (
            "nonzero 1h cache_creation count",
            json!({"usage": {
                "input_tokens": 10, "output_tokens": 2,
                "cache_creation_input_tokens": 5,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 5}
            }}),
        ),
        (
            "cache_creation counts do not sum to cache_creation_input_tokens",
            json!({"usage": {
                "input_tokens": 10, "output_tokens": 2,
                "cache_creation_input_tokens": 10,
                "cache_creation": {"ephemeral_5m_input_tokens": 4, "ephemeral_1h_input_tokens": 0}
            }}),
        ),
        (
            "malformed cache_creation_input_tokens with zero cache_creation",
            json!({"usage": {
                "input_tokens": 10, "output_tokens": 2,
                "cache_creation_input_tokens": "bad",
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0}
            }}),
        ),
        (
            "extra key inside cache_creation",
            json!({"usage": {
                "input_tokens": 10, "output_tokens": 2,
                "cache_creation_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0, "extra": 0}
            }}),
        ),
        (
            "missing 1h key inside cache_creation",
            json!({"usage": {
                "input_tokens": 10, "output_tokens": 2,
                "cache_creation_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 0}
            }}),
        ),
        (
            "non-object cache_creation",
            json!({"usage": {"input_tokens": 10, "output_tokens": 2, "cache_creation": null}}),
        ),
    ];
    for (label, body) in invalid_anthropic {
        let u = accounting::usage("anthropic", &body, false);
        assert!(u.unknown_categories, "{label} must stay unknown_categories");
    }

    let openai_with_anthropic_keys = json!({"usage": {
        "prompt_tokens": 10, "completion_tokens": 2,
        "service_tier": "standard", "inference_geo": "global"
    }});
    assert!(
        accounting::usage("openai", &openai_with_anthropic_keys, false).unknown_categories,
        "anthropic metadata keys must stay unknown on openai"
    );

    // output_tokens_details: Anthropic accepts only {"thinking_tokens": u64}.
    let thinking_ok = accounting::usage(
        "anthropic",
        &json!({"usage": {
            "input_tokens": 10, "output_tokens": 7,
            "output_tokens_details": {"thinking_tokens": 3}
        }}),
        false,
    );
    assert!(!thinking_ok.unknown_categories);
    assert_eq!(thinking_ok.reasoning, Some(3));

    let thinking_zero = accounting::usage(
        "anthropic",
        &json!({"usage": {
            "input_tokens": 10, "output_tokens": 7,
            "output_tokens_details": {"thinking_tokens": 0}
        }}),
        false,
    );
    assert!(!thinking_zero.unknown_categories);
    assert_eq!(thinking_zero.reasoning, Some(0));

    let thinking_exceeds_output = accounting::usage(
        "anthropic",
        &json!({"usage": {
            "input_tokens": 10, "output_tokens": 7,
            "output_tokens_details": {"thinking_tokens": 8}
        }}),
        false,
    );
    assert_eq!(thinking_exceeds_output.reasoning, Some(8));
    let sample_price: PriceSnapshot = serde_json::from_value(json!({
        "id": "fictional-rate", "provider": "anthropic",
        "route": accounting::route_identity("http://127.0.0.1:1/v1/messages", None).unwrap(),
        "model": "claude-haiku-5-5", "currency": "USD",
        "valid_from": "2026-01-01T00:00:00Z", "valid_until": "2099-01-01T00:00:00Z",
        "basis": "inclusive",
        "rates": {
            "input": {"micro_units": 1_000_000, "per_tokens": 1_000_000},
            "output": {"micro_units": 2_000_000, "per_tokens": 1_000_000}
        }
    }))
    .unwrap();
    let submitted = sample_price.valid_from;
    assert!(
        calculate(Some(&sample_price), submitted, &thinking_exceeds_output).is_err(),
        "thinking_tokens above output_tokens must not give a cost"
    );

    let invalid_output_details = [
        ("empty object", json!({})),
        ("extra key", json!({"thinking_tokens": 3, "other": 0})),
        ("negative thinking_tokens", json!({"thinking_tokens": -1})),
        ("string thinking_tokens", json!({"thinking_tokens": "3"})),
        ("null thinking_tokens", json!({"thinking_tokens": null})),
        ("non-object", Value::Null),
    ];
    for (label, details) in invalid_output_details {
        let u = accounting::usage(
            "anthropic",
            &json!({"usage": {"input_tokens": 10, "output_tokens": 7, "output_tokens_details": details}}),
            false,
        );
        assert!(
            u.unknown_categories,
            "anthropic output_tokens_details ({label}) must stay unknown_categories"
        );
    }
    assert!(
        accounting::usage(
            "openai",
            &json!({"usage": {"prompt_tokens": 10, "completion_tokens": 7, "output_tokens_details": {"thinking_tokens": 3}}}),
            false,
        )
        .unknown_categories,
        "output_tokens_details must stay unknown on openai"
    );
}

#[test]
fn malformed_openai_usage_details_are_flagged_as_unknown() {
    let valid = json!({"usage": {
        "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
        "prompt_tokens_details": {"cached_tokens": 4},
        "completion_tokens_details": {"reasoning_tokens": 2}
    }});
    let ok = accounting::usage("openai", &valid, false);
    assert!(!ok.unknown_categories, "valid details must stay known");
    assert_eq!((ok.cache_read, ok.reasoning), (Some(4), Some(2)));

    let malformed_cases = [
        (
            "string cached_tokens",
            json!({"usage": {"prompt_tokens": 10, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": "4"}}}),
        ),
        (
            "negative cached_tokens",
            json!({"usage": {"prompt_tokens": 10, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": -1}}}),
        ),
        (
            "null cached_tokens",
            json!({"usage": {"prompt_tokens": 10, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": null}}}),
        ),
        (
            "string reasoning_tokens",
            json!({"usage": {"prompt_tokens": 10, "completion_tokens": 5, "completion_tokens_details": {"reasoning_tokens": "2"}}}),
        ),
        (
            "negative reasoning_tokens",
            json!({"usage": {"prompt_tokens": 10, "completion_tokens": 5, "completion_tokens_details": {"reasoning_tokens": -1}}}),
        ),
        (
            "null reasoning_tokens",
            json!({"usage": {"prompt_tokens": 10, "completion_tokens": 5, "completion_tokens_details": {"reasoning_tokens": null}}}),
        ),
    ];
    for (label, body) in malformed_cases {
        let u = accounting::usage("openai", &body, false);
        assert!(
            u.unknown_categories,
            "malformed OpenAI usage detail ({label}) was not flagged as unknown_categories"
        );
    }
}

/// The complete usage of a standard reply, as each provider documents it.
fn standard(provider: &str) -> Value {
    if provider == "anthropic" {
        json!({"usage": {
            "input_tokens": 26, "output_tokens": 3,
            "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0,
            "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0},
            "output_tokens_details": {"thinking_tokens": 0},
            "service_tier": "standard", "inference_geo": "global"
        }})
    } else {
        json!({"service_tier": "default", "usage": {
            "prompt_tokens": 24, "completion_tokens": 9, "total_tokens": 33,
            "prompt_tokens_details": {"cached_tokens": 0},
            "completion_tokens_details": {"reasoning_tokens": 6}
        }})
    }
}

/// Each of these alone made the cost of a standard reply unknown.
#[test]
fn standard_speed_and_zero_server_tool_counts_keep_a_known_cost() {
    let tools = json!({"web_search_requests": 0, "web_fetch_requests": 0});
    for (key, value) in [("speed", json!("standard")), ("server_tool_use", tools)] {
        let mut body = standard("anthropic");
        assert!(!accounting::usage("anthropic", &body, false).unknown_categories);
        body["usage"][key] = value;
        let usage = accounting::usage("anthropic", &body, false);
        assert!(!usage.unknown_categories, "{key}");
        assert_eq!((usage.input, usage.output), (Some(26), Some(3)));
    }
}

/// The tier of an OpenAI reply is beside `usage`, not in it.
#[test]
fn openai_tier_and_total_must_match_a_standard_reply() {
    let known = |body: &Value| !accounting::usage("openai", body, false).unknown_categories;
    assert!(known(&standard("openai")));
    let mut wrong = Vec::new();
    for tier in ["priority", "flex", "scale", "auto", "fast", "other", ""] {
        let mut body = standard("openai");
        body["service_tier"] = json!(tier);
        if known(&body) {
            wrong.push(format!("tier {tier:?}"));
        }
    }
    for total in [json!(999), json!(0), json!("33"), json!(-1), Value::Null] {
        let mut body = standard("openai");
        body["usage"]["total_tokens"] = total.clone();
        if known(&body) {
            wrong.push(format!("total {total}"));
        }
    }
    assert!(wrong.is_empty(), "known cost with {wrong:?}");
}
